//! The node on real sockets: a VARA-style TCP server for the local program, and
//! a client of each modem's command and data ports.
//!
//! The program side follows VardeFM's own server (one client per port, a new
//! connection replaces the old one, lines end in CR), including how it keeps a
//! `DISCONNECT` from overtaking data written just before it on the other socket.

use crate::config::{Config, Modem};
use crate::node::{In, Node, Out};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Slot = Arc<Mutex<Option<TcpStream>>>;

/// How often the data reader checks for an empty socket.
const DATA_POLL: Duration = Duration::from_millis(5);
/// How long after DISCONNECT the data socket must still be found empty.
const DRAIN_QUIET: Duration = Duration::from_millis(50);
/// Longest a DISCONNECT is held back waiting for the data reader.
const SYNC_LIMIT: Duration = Duration::from_millis(500);
/// How often the node's timers run.
const TICK: Duration = Duration::from_millis(20);
/// Wait between attempts to reach the modem.
const MODEM_RETRY: Duration = Duration::from_secs(2);

/// A running node.
pub struct Daemon {
    /// Where the local program connects.
    pub cmd_addr: SocketAddr,
    pub data_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Daemon {
    /// Listen for the program and start connecting to the modem. A listen port
    /// of 0 picks free ports. `quiet`: do not print the log.
    pub fn start(cfg: &Config, quiet: bool) -> io::Result<Self> {
        if cfg.modems.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the configuration has no modem"));
        }
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let data_port = if cfg.listen.1 == 0 { 0 } else { cfg.listen.1 + 1 };
        let prog = ProgPort::bind(&cfg.listen.0, cfg.listen.1, data_port, tx.clone(), stop.clone())?;
        let (cmd_addr, data_addr) = (prog.cmd_addr, prog.data_addr);
        let modems: Vec<ModemPort> = cfg
            .modems
            .iter()
            .enumerate()
            .map(|(m, modem)| ModemPort::start(m, modem, tx.clone(), stop.clone()))
            .collect();
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.subsec_nanos() ^ d.as_secs() as u32);
        let mut node = Node::new(cfg.node_config(), seed);
        let stopping = stop.clone();
        let handle = thread::spawn(move || {
            let start = Instant::now();
            while !stopping.load(Ordering::Relaxed) {
                let first = rx.recv_timeout(TICK);
                let now = start.elapsed().as_secs_f64();
                match first {
                    Ok(input) => {
                        node.input(now, input);
                        while let Ok(input) = rx.try_recv() {
                            node.input(now, input);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => node.tick(now),
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                for out in node.take_output() {
                    match out {
                        Out::ProgLine(line) => write_to(&prog.cmd, format!("{line}\r").as_bytes()),
                        Out::ProgData(data) => write_to(&prog.data, &data),
                        Out::ModemLine(m, line) => write_to(&modems[m].cmd, format!("{line}\r").as_bytes()),
                        Out::ModemData(m, data) => write_to(&modems[m].data, &data),
                        Out::Log(line) if !quiet => println!("[{now:9.1}] {line}"),
                        Out::Log(_) => {}
                    }
                }
            }
            for slot in [&prog.cmd, &prog.data].into_iter().chain(modems.iter().flat_map(|m| [&m.cmd, &m.data])) {
                close(slot);
            }
        });
        Ok(Self { cmd_addr, data_addr, stop, handle: Some(handle) })
    }

    /// Run until the process ends.
    pub fn wait(mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn write_to(slot: &Slot, bytes: &[u8]) {
    let mut guard = slot.lock().unwrap();
    if let Some(stream) = guard.as_mut() {
        if stream.write_all(bytes).is_err() {
            // The stream stays in its slot: shutting it down ends its reader,
            // and the reader reports that the client is gone.
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn close(slot: &Slot) {
    if let Some(stream) = slot.lock().unwrap().take() {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

fn tune(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
}

// ---- The local program ------------------------------------------------------

/// Shared between the data reader and the command reader.
struct DataSync {
    epoch: Instant,
    /// Microseconds since `epoch` when the data reader last found its socket empty.
    empty_at: AtomicU64,
    /// A data client is connected.
    connected: AtomicBool,
}

impl DataSync {
    fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    /// Wait until a read that began [`DRAIN_QUIET`] after this call has found the
    /// data socket empty: everything the program wrote before its DISCONNECT is
    /// then ahead of it in the queue.
    fn wait_drained(&self) {
        if !self.connected.load(Ordering::Acquire) {
            return;
        }
        let t = self.now_us() + DRAIN_QUIET.as_micros() as u64;
        let start = Instant::now();
        while self.empty_at.load(Ordering::Acquire) <= t && start.elapsed() < SYNC_LIMIT {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

struct ProgPort {
    cmd_addr: SocketAddr,
    data_addr: SocketAddr,
    cmd: Slot,
    data: Slot,
}

impl ProgPort {
    fn bind(host: &str, cmd_port: u16, data_port: u16, tx: Sender<In>, stop: Arc<AtomicBool>) -> io::Result<Self> {
        let cmd = TcpListener::bind((host, cmd_port))?;
        let data = TcpListener::bind((host, data_port))?;
        let sync = Arc::new(DataSync {
            epoch: Instant::now(),
            empty_at: AtomicU64::new(0),
            connected: AtomicBool::new(false),
        });
        let port = Self {
            cmd_addr: cmd.local_addr()?,
            data_addr: data.local_addr()?,
            cmd: Arc::default(),
            data: Arc::default(),
        };
        spawn_acceptor(cmd, port.cmd.clone(), tx.clone(), stop.clone(), sync.clone(), true)?;
        spawn_acceptor(data, port.data.clone(), tx, stop, sync, false)?;
        Ok(port)
    }
}

fn spawn_acceptor(
    listener: TcpListener,
    slot: Slot,
    tx: Sender<In>,
    stop: Arc<AtomicBool>,
    sync: Arc<DataSync>,
    is_cmd: bool,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    // Which connection is the port's current client (0: none). Changed only
    // with the slot locked.
    let current = Arc::new(AtomicU64::new(0));
    let mut next_id = 0;
    thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    tune(&stream);
                    let Ok(reader) = stream.try_clone() else { continue };
                    next_id += 1;
                    let id = next_id;
                    {
                        let mut guard = slot.lock().unwrap();
                        if let Some(old) = guard.replace(stream) {
                            // The old client never said goodbye: its session
                            // must not pass to the new one.
                            let _ = old.shutdown(Shutdown::Both);
                            if is_cmd {
                                let _ = tx.send(In::ProgClosed);
                            }
                        }
                        current.store(id, Ordering::Release);
                    }
                    let (tx, slot, sync, current) = (tx.clone(), slot.clone(), sync.clone(), current.clone());
                    if is_cmd {
                        thread::spawn(move || prog_cmd_loop(reader, tx, slot, sync, current, id));
                    } else {
                        sync.connected.store(true, Ordering::Release);
                        thread::spawn(move || prog_data_loop(reader, tx, slot, sync, current, id));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(20)),
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    Ok(())
}

/// A reader ends. If its connection is still the port's client, clear the slot
/// and run `gone` before another client can take its place.
fn release(slot: &Slot, current: &AtomicU64, id: u64, gone: impl FnOnce()) {
    let mut guard = slot.lock().unwrap();
    if current.load(Ordering::Acquire) == id {
        current.store(0, Ordering::Release);
        *guard = None;
        gone();
    }
}

fn prog_data_loop(
    mut stream: TcpStream,
    tx: Sender<In>,
    slot: Slot,
    sync: Arc<DataSync>,
    current: Arc<AtomicU64>,
    id: u64,
) {
    let _ = stream.set_read_timeout(Some(DATA_POLL));
    let mut buf = [0u8; 8192];
    loop {
        // Taken before the read: a read that times out proves the socket was
        // empty from this moment on.
        let read_started = sync.now_us();
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx.send(In::ProgData(buf[..n].to_vec())).is_err() {
                    return;
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                sync.empty_at.store(read_started, Ordering::Release);
            }
            Err(_) => break,
        }
    }
    release(&slot, &current, id, || sync.connected.store(false, Ordering::Release));
}

/// Read CR- or LF-terminated lines until the stream ends.
fn read_lines(stream: &mut TcpStream, mut line_read: impl FnMut(String) -> bool) {
    let mut buf = [0u8; 8192];
    let mut line = Vec::new();
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for &b in &buf[..n] {
            if b == b'\r' || b == b'\n' {
                if !line.is_empty() {
                    let s = String::from_utf8_lossy(&line).into_owned();
                    line.clear();
                    if !line_read(s) {
                        return;
                    }
                }
            } else {
                line.push(b);
            }
        }
    }
}

fn prog_cmd_loop(
    mut stream: TcpStream,
    tx: Sender<In>,
    slot: Slot,
    sync: Arc<DataSync>,
    current: Arc<AtomicU64>,
    id: u64,
) {
    read_lines(&mut stream, |line| {
        if line.trim().eq_ignore_ascii_case("DISCONNECT") {
            sync.wait_drained();
        }
        tx.send(In::ProgLine(line)).is_ok()
    });
    release(&slot, &current, id, || {
        let _ = tx.send(In::ProgClosed);
    });
}

// ---- The modems -------------------------------------------------------------

struct ModemPort {
    cmd: Slot,
    data: Slot,
}

impl ModemPort {
    /// Keep a connection to the two ports of modem `m`, for as long as `stop` is false.
    fn start(m: usize, modem: &Modem, tx: Sender<In>, stop: Arc<AtomicBool>) -> Self {
        let port = Self { cmd: Arc::default(), data: Arc::default() };
        let (cmd, data) = (port.cmd.clone(), port.data.clone());
        let modem = modem.clone();
        thread::spawn(move || {
            let (host, cmd_port, data_port) = (modem.host.as_str(), modem.cmd_port, modem.data_port);
            while !stop.load(Ordering::Relaxed) {
                let streams =
                    TcpStream::connect((host, cmd_port)).and_then(|c| Ok((c, TcpStream::connect((host, data_port))?)));
                if let Ok((c, d)) = streams {
                    if serve_modem(m, c, d, &tx, &cmd, &data).is_err() {
                        return;
                    }
                }
                let wait = Instant::now();
                while wait.elapsed() < MODEM_RETRY && !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        });
        port
    }
}

/// One connection to modem `m`, until either socket ends. `Err`: the node is gone.
fn serve_modem(
    m: usize,
    mut cmd: TcpStream,
    data: TcpStream,
    tx: &Sender<In>,
    cmd_slot: &Slot,
    data_slot: &Slot,
) -> Result<(), ()> {
    tune(&cmd);
    tune(&data);
    let (Ok(cmd_writer), Ok(data_writer), Ok(cmd_closer)) = (cmd.try_clone(), data.try_clone(), cmd.try_clone()) else {
        return Ok(());
    };
    *cmd_slot.lock().unwrap() = Some(cmd_writer);
    *data_slot.lock().unwrap() = Some(data_writer);
    tx.send(In::ModemUp(m)).map_err(|_| ())?;
    let data_tx = tx.clone();
    let reader = thread::spawn(move || {
        let mut data = data;
        let mut buf = [0u8; 8192];
        loop {
            match data.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if data_tx.send(In::ModemData(m, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
        // One socket without the other is no use.
        let _ = cmd_closer.shutdown(Shutdown::Both);
    });
    read_lines(&mut cmd, |line| tx.send(In::ModemLine(m, line)).is_ok());
    close(cmd_slot);
    close(data_slot);
    let _ = reader.join();
    tx.send(In::ModemDown(m)).map_err(|_| ())
}
