//! Two VardeNet nodes in front of two real VardeFM modems, joined by VardeFM's
//! simulated FM link (`sim-pair`). One hop: this checks that the node reads the
//! real modem's host interface correctly. Several hops are in tests/fakeair.rs,
//! and one test here has a relay with two modems between two such links.
//!
//! Set VARDENET_TEST_VERBOSE=1 to print both nodes' logs and every transmission.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use vardefm_tnc::simpair::{SimPair, SimPairConfig};
use vardenet::config::{Config, Modem};
use vardenet::net::Daemon;
use vardenet::node::{Net, Timers};
use vardenet::topology::Topology;

const TIMEOUT: Duration = Duration::from_secs(120);
/// Simulated seconds per real second.
const SPEED: f64 = 20.0;

fn verbose() -> bool {
    std::env::var("VARDENET_TEST_VERBOSE").is_ok()
}

/// A minimal program on a node's command and data ports.
struct Host {
    name: &'static str,
    cmd: TcpStream,
    data: TcpStream,
    lines: Receiver<String>,
    seen: Vec<String>,
    rx: Arc<Mutex<Vec<u8>>>,
}

impl Host {
    fn connect(name: &'static str, node: &Daemon) -> Self {
        let cmd = TcpStream::connect(node.cmd_addr).unwrap();
        let data = TcpStream::connect(node.data_addr).unwrap();
        let (tx, lines) = channel();
        let mut r = cmd.try_clone().unwrap();
        thread::spawn(move || {
            let mut buf = [0u8; 1024];
            let mut line = Vec::new();
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                for &b in &buf[..n] {
                    if b == b'\r' {
                        let _ = tx.send(String::from_utf8_lossy(&line).into_owned());
                        line.clear();
                    } else {
                        line.push(b);
                    }
                }
            }
        });
        let rx = Arc::new(Mutex::new(Vec::new()));
        let (rx2, mut d) = (rx.clone(), data.try_clone().unwrap());
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = d.read(&mut buf) {
                if n == 0 {
                    break;
                }
                rx2.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        // Give the node's acceptor threads a moment to register both sockets.
        thread::sleep(Duration::from_millis(100));
        Self { name, cmd, data, lines, seen: Vec::new(), rx }
    }

    fn send(&mut self, line: &str) {
        self.cmd.write_all(format!("{line}\r").as_bytes()).unwrap();
    }

    /// Wait for a line starting with `prefix`, skipping (but recording) others.
    fn expect(&mut self, prefix: &str) -> String {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) => {
                    self.seen.push(l.clone());
                    if l.starts_with(prefix) {
                        return l;
                    }
                }
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                    panic!("{}: no '{prefix}' line; saw {:?}", self.name, self.seen)
                }
            }
        }
    }

    /// The answer to the last command, skipping lines such as PTT, BUSY and BUFFER.
    fn reply(&mut self) -> String {
        loop {
            let l = self.expect("");
            if l == "OK" || l == "WRONG" {
                return l;
            }
        }
    }

    fn command(&mut self, line: &str) {
        self.send(line);
        assert_eq!(self.reply(), "OK", "{}: {line}", self.name);
    }

    fn write(&mut self, bytes: &[u8]) {
        self.data.write_all(bytes).unwrap();
    }

    fn wait_rx(&self, n: usize) -> Vec<u8> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let got = self.rx.lock().unwrap().clone();
            if got.len() >= n {
                return got;
            }
            assert!(Instant::now() < deadline, "{}: received only {} of {n} bytes", self.name, got.len());
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn count(&self, line: &str) -> usize {
        self.seen.iter().filter(|l| *l == line).count()
    }
}

/// All 256 byte values (CR and 0x00 included), then pseudo-random bytes.
fn payload(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|i| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if i < 256 {
                i as u8
            } else {
                (x >> 24) as u8
            }
        })
        .collect()
}

struct Pair {
    // Dropped in this order: the programs' nodes first, then the modems.
    a: Daemon,
    b: Daemon,
    _sim: SimPair,
}

/// Two real modems on a simulated FM link.
fn link(mode: &str) -> SimPair {
    SimPair::start(SimPairConfig {
        mode: mode.into(),
        cnr_db: Some(20.0),
        speed: SPEED,
        a_port: 0,
        b_port: 0,
        verbose: verbose(),
        ..SimPairConfig::default()
    })
    .unwrap()
}

/// The net LA1AA-7 - (relays) - LA9ZZ-7, with a program's call sign at each end.
fn topology(chain: &str) -> Topology {
    let stations: BTreeMap<String, String> =
        [("LA1AA", "LA1AA-7"), ("LA9ZZ", "LA9ZZ-7")].iter().map(|(s, n)| (s.to_string(), n.to_string())).collect();
    Topology::new(&[chain.to_string()], &stations).unwrap()
}

/// A node in front of the given modems (command and data address of each).
/// `on_second`: the neighbours it reaches on its second modem.
fn node(call: &str, topology: &Topology, modems: &[(SocketAddr, SocketAddr)], on_second: &[&str]) -> Daemon {
    // The node's clock is real time and the link runs 20 times faster, so the
    // waits are 20 times shorter here.
    let d = Timers::default();
    let timers = Timers {
        linger_s: d.linger_s / SPEED,
        yield_s: d.yield_s / SPEED,
        backoff_s: d.backoff_s / SPEED,
        hello_s: d.hello_s / SPEED * 4.0,
        ..d
    };
    let modems = modems.iter().zip(["vhf", "uhf"]).map(|((cmd, data), name)| Modem {
        name: name.to_string(),
        host: "127.0.0.1".to_string(),
        cmd_port: cmd.port(),
        data_port: data.port(),
    });
    let mut net = Net::new("TESTNET", topology.clone());
    net.neighbours = on_second.iter().map(|n| (n.to_string(), 1)).collect();
    let cfg = Config {
        node: call.to_string(),
        listen: ("127.0.0.1".to_string(), 0),
        modems: modems.collect(),
        direct: 0,
        nets: vec![net],
        timers,
    };
    Daemon::start(&cfg, !verbose()).unwrap()
}

/// Two modems on a simulated link, with a node in front of each.
fn pair(mode: &str) -> Pair {
    let sim = link(mode);
    let topology = topology("LA1AA-7 - LA9ZZ-7");
    let a = node("LA1AA-7", &topology, &[sim.addrs[0]], &[]);
    let b = node("LA9ZZ-7", &topology, &[sim.addrs[1]], &[]);
    // Both nodes have reached their modems and set their call signs.
    thread::sleep(Duration::from_millis(400));
    Pair { a, b, _sim: sim }
}

fn programs(p: &Pair) -> (Host, Host) {
    programs_at(&p.a, &p.b)
}

fn programs_at(a: &Daemon, b: &Daemon) -> (Host, Host) {
    let (mut a, mut b) = (Host::connect("A", a), Host::connect("B", b));
    a.command("MYCALL LA1AA");
    a.command("LISTEN ON");
    b.command("MYCALL LA9ZZ LA8YY");
    b.command("LISTEN ON");
    (a, b)
}

/// Simulated seconds since `t`.
fn sim_s(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * SPEED
}

fn session(mode: &str) {
    let bw = mode.to_ascii_uppercase();
    let p = pair(mode);
    let (mut a, mut b) = programs(&p);

    let t = Instant::now();
    a.command("CONNECT LA1AA LA9ZZ VIA TESTNET");
    assert_eq!(a.expect("CONNECTED"), format!("CONNECTED LA1AA LA9ZZ {bw}"));
    let connect_s = sim_s(t);
    b.expect("PENDING");
    assert_eq!(b.expect("CONNECTED"), format!("CONNECTED LA1AA LA9ZZ {bw}"));

    // Data both ways, in turns, as a Winlink exchange goes.
    let (out, back) = (payload(4000, 1), payload(6000, 2));
    let t = Instant::now();
    a.write(&out);
    assert_eq!(b.wait_rx(out.len()), out);
    b.write(&back);
    assert_eq!(a.wait_rx(back.len()), back);
    let data_s = sim_s(t);
    assert_eq!(a.expect("BUFFER 0"), "BUFFER 0");

    // Let the link session end, then send again: the circuit is still there
    // and the delay is what one more hop would add to a change of direction.
    thread::sleep(Duration::from_secs_f64(Timers::default().linger_s / SPEED + 1.0));
    let t = Instant::now();
    b.write(b"again");
    assert!(a.wait_rx(back.len() + 5).ends_with(b"again"));
    let turn_s = sim_s(t);

    // DISCONNECT right after a write: everything written is delivered first.
    let last = payload(2500, 3);
    a.write(&last);
    a.send("DISCONNECT");
    a.expect("DISCONNECTED");
    b.expect("DISCONNECTED");
    thread::sleep(Duration::from_millis(200));
    let got = b.wait_rx(out.len() + last.len());
    assert_eq!(got[out.len()..], last[..]);
    assert_eq!((a.count("DISCONNECTED"), b.count("DISCONNECTED")), (1, 1));
    println!(
        "{mode}: circuit connected in {connect_s:.1} s, 4 kB out and 6 kB back in {data_s:.1} s, \
         5 bytes over a new link session in {turn_s:.1} s (simulated time)"
    );
}

#[test]
fn narrow() {
    session("narrow");
}

#[test]
fn wide() {
    session("wide");
}

#[test]
fn abort_and_call_again() {
    let p = pair("narrow");
    let (mut a, mut b) = programs(&p);
    a.command("CONNECT LA1AA LA9ZZ VIA TESTNET");
    a.expect("CONNECTED");
    b.expect("CONNECTED");
    a.write(&payload(3000, 4));
    a.command("ABORT");
    a.expect("DISCONNECTED");
    b.expect("DISCONNECTED");

    // The called side calls back, without VIA: LA1AA is a station of the net.
    b.command("CONNECT LA9ZZ LA1AA");
    assert_eq!(b.expect("CONNECTED"), "CONNECTED LA9ZZ LA1AA NARROW");
    a.expect("PENDING");
    assert_eq!(a.expect("CONNECTED"), "CONNECTED LA9ZZ LA1AA NARROW");
    let before = a.rx.lock().unwrap().len();
    b.write(b"hello again");
    assert!(a.wait_rx(before + 11).ends_with(b"hello again"));
    b.command("DISCONNECT");
    a.expect("DISCONNECTED");
    b.expect("DISCONNECTED");
}

#[test]
fn direct_call_between_the_same_two_stations() {
    let p = pair("narrow");
    let (mut a, mut b) = programs(&p);
    // LA8YY is a call sign of B's program but not a station of the net, so this
    // is an ordinary modem session, passed through by both nodes.
    a.command("CONNECT LA1AA LA8YY");
    assert_eq!(a.expect("CONNECTED"), "CONNECTED LA1AA LA8YY NARROW");
    b.expect("PENDING");
    assert_eq!(b.expect("CONNECTED"), "CONNECTED LA1AA LA8YY NARROW");
    let (out, back) = (payload(1500, 5), payload(1500, 6));
    a.write(&out);
    assert_eq!(b.wait_rx(out.len()), out);
    b.write(&back);
    assert_eq!(a.wait_rx(back.len()), back);
    a.command("DISCONNECT");
    a.expect("DISCONNECTED");
    b.expect("DISCONNECTED");

    // And a circuit right after it.
    a.command("CONNECT LA1AA LA9ZZ VIA TESTNET");
    assert_eq!(a.expect("CONNECTED"), "CONNECTED LA1AA LA9ZZ NARROW");
    b.expect("CONNECTED");
}

/// Two hops over four real modems: the relay has one modem on each link, so it
/// passes on what it receives while it is still receiving.
#[test]
fn a_relay_with_two_modems() {
    // Dropped in this order: the nodes first, then the modems.
    let (west, east) = (link("narrow"), link("narrow"));
    let topology = topology("LA1AA-7 - LA5RR-7 - LA9ZZ-7");
    let a = node("LA1AA-7", &topology, &[west.addrs[0]], &[]);
    let relay = node("LA5RR-7", &topology, &[west.addrs[1], east.addrs[0]], &["LA9ZZ-7"]);
    let z = node("LA9ZZ-7", &topology, &[east.addrs[1]], &[]);
    thread::sleep(Duration::from_millis(400));
    let (mut pa, mut pz) = programs_at(&a, &z);

    let t = Instant::now();
    pa.command("CONNECT LA1AA LA9ZZ VIA TESTNET");
    assert_eq!(pa.expect("CONNECTED"), "CONNECTED LA1AA LA9ZZ NARROW");
    let connect_s = sim_s(t);
    pz.expect("PENDING");
    assert_eq!(pz.expect("CONNECTED"), "CONNECTED LA1AA LA9ZZ NARROW");

    let (out, back) = (payload(4000, 1), payload(6000, 2));
    let t = Instant::now();
    pa.write(&out);
    assert_eq!(pz.wait_rx(out.len()), out);
    pz.write(&back);
    assert_eq!(pa.wait_rx(back.len()), back);
    let data_s = sim_s(t);

    let last = payload(2500, 3);
    pa.write(&last);
    pa.send("DISCONNECT");
    pa.expect("DISCONNECTED");
    pz.expect("DISCONNECTED");
    thread::sleep(Duration::from_millis(200));
    let got = pz.wait_rx(out.len() + last.len());
    assert_eq!(got[out.len()..], last[..]);
    assert_eq!((pa.count("DISCONNECTED"), pz.count("DISCONNECTED")), (1, 1));
    println!(
        "narrow, two hops through a relay with two modems: circuit connected in {connect_s:.1} s, \
         4 kB out and 6 kB back in {data_s:.1} s (simulated time)"
    );
    drop((a, relay, z));
}
