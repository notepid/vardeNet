//! One VardeNet node as a state machine: the local program on one side, the
//! modems on the other. It has no sockets, threads or clock: feed it input with
//! the time, and collect its output.
//!
//! A modem holds one session at a time, so each of the node's modems is always
//! in one of a few radio states: idle, calling a neighbour, in a link session
//! with a neighbour (exchanging [`Frame`]s), or passing a direct session through
//! to the program. Every neighbour is reached on one modem (see [`Net`]), and
//! the modems work at the same time: a relay with a radio for each side keeps
//! both sessions up.

use crate::circuit::{Circuit, End, Side};
use crate::frame::{self, reason, CircuitId, Frame, Item, MAX_DATA, MAX_VISITED, PROTOCOL_VERSION, RESET_ACK};
use crate::host::{self, ModemMsg, ProgCmd};
use crate::topology::Topology;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Bytes we let wait in the modem. Enough to fill its longest burst, small
/// enough that little is written twice when a session drops.
const WINDOW: usize = 8192;
/// After a session ends, frames still arriving on the data port belong to it for
/// this long (the modem's two sockets are not ordered against each other).
const TAIL_S: f64 = 2.0;
/// A session we asked the modem to close is aborted after this long.
const CLOSING_GUARD_S: f64 = 60.0;

/// All in seconds unless noted.
#[derive(Clone, Debug)]
pub struct Timers {
    /// A link session with nothing to carry stays open this long.
    pub linger_s: f64,
    /// The neighbour must say HELLO within this.
    pub hello_s: f64,
    /// A link session where nothing at all moves is closed after this.
    pub quiet_s: f64,
    /// The called station must answer a circuit within this.
    pub setup_s: f64,
    /// A frame that no neighbour takes for this long breaks its circuit.
    pub stall_s: f64,
    /// A circuit on which nothing moves for this long is broken. Long, because
    /// a station sees nothing while an earlier hop is still taking a large
    /// message from the hop before it.
    pub idle_s: f64,
    /// First wait after a failed call; doubles up to eight times this.
    pub backoff_s: f64,
    /// Wait before calling a neighbour that just left us for another one.
    pub yield_s: f64,
    /// A direct call that cannot start within this fails.
    pub direct_wait_s: f64,
    /// Failed calls in a row before a circuit not yet started tries another path.
    pub reroute_after: u32,
    /// Bytes one circuit may queue at this node.
    pub max_queue: usize,
}

impl Default for Timers {
    fn default() -> Self {
        Self {
            linger_s: 20.0,
            hello_s: 10.0,
            quiet_s: 60.0,
            setup_s: 120.0,
            stall_s: 300.0,
            idle_s: 3600.0,
            backoff_s: 5.0,
            yield_s: 10.0,
            direct_wait_s: 120.0,
            reroute_after: 3,
            max_queue: 1 << 20,
        }
    }
}

/// A net, and the modems this node reaches its neighbours on. The modems are
/// indexes into [`NodeConfig::modems`].
#[derive(Clone, Debug)]
pub struct Net {
    pub name: String,
    pub topology: Topology,
    /// The modem for the neighbours not named in `neighbours`.
    pub modem: usize,
    /// Neighbours on another modem.
    pub neighbours: BTreeMap<String, usize>,
}

impl Net {
    /// A net with all its neighbours on the first modem.
    pub fn new(name: impl Into<String>, topology: Topology) -> Self {
        Self { name: name.into(), topology, modem: 0, neighbours: BTreeMap::new() }
    }

    /// The modem this node calls `neighbour` on.
    pub fn modem_for(&self, neighbour: &str) -> usize {
        self.neighbours.get(neighbour).copied().unwrap_or(self.modem)
    }
}

#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// This node's call sign on the air, the same on every modem.
    pub node: String,
    pub nets: Vec<Net>,
    /// The modems' names, for the log. One radio each; at least one.
    pub modems: Vec<String>,
    /// The modem for direct calls. It alone listens for the program's call
    /// signs, and its `PTT`, `BUSY` and `IAMALIVE` lines go to the program.
    pub direct: usize,
    pub timers: Timers,
}

impl NodeConfig {
    /// One modem, which every net uses.
    pub fn single(node: impl Into<String>, nets: Vec<Net>, timers: Timers) -> Self {
        Self { node: node.into(), nets, modems: vec!["modem".to_string()], direct: 0, timers }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum In {
    /// A command line from the local program (without the CR).
    ProgLine(String),
    /// Bytes from the local program's data port.
    ProgData(Vec<u8>),
    /// The local program closed its command port.
    ProgClosed,
    /// The connection to a modem is up. Here and below, the number is the
    /// modem's index in [`NodeConfig::modems`].
    ModemUp(usize),
    ModemLine(usize, String),
    ModemData(usize, Vec<u8>),
    /// The connection to a modem is lost.
    ModemDown(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    ProgLine(String),
    ProgData(Vec<u8>),
    /// For the modem with this index.
    ModemLine(usize, String),
    ModemData(usize, Vec<u8>),
    /// For the operator.
    Log(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LState {
    /// OPEN sent, no answer yet.
    Opening,
    Open,
    /// The program sent DISCONNECT; our CLOSE is not acknowledged yet.
    Closing,
}

/// What the local program is doing.
#[derive(Debug)]
enum Local {
    None,
    Circuit {
        id: CircuitId,
        state: LState,
        since: f64,
    },
    /// A direct call waiting for the radio.
    DirectWait {
        line: String,
        source: String,
        target: String,
        since: f64,
    },
    /// A direct call or session, passed through to the modem.
    Direct,
}

#[derive(Debug)]
struct Session {
    peer: String,
    since: f64,
    hello_rx: bool,
    /// Received bytes that are not a whole frame yet.
    rx: Vec<u8>,
    /// We told the peer we have nothing more, and that is still true.
    idle_sent: bool,
    peer_idle: bool,
    /// When a frame last arrived, was written, or the modem's queue moved.
    last_activity: f64,
    /// When we asked the modem to end the session.
    closing: Option<f64>,
    aborted: bool,
}

#[derive(Debug)]
enum Radio {
    /// No connection to the modem.
    Down,
    Idle,
    Calling {
        peer: String,
    },
    Link(Session),
    /// A session nobody wanted; ABORT sent.
    Closing,
    DirectCalling {
        source: String,
        target: String,
    },
    Direct,
}

#[derive(Debug)]
struct Tail {
    peer: String,
    rx: Vec<u8>,
    until: f64,
}

#[derive(Debug, Default)]
struct PeerState {
    /// Failed calls in a row.
    fails: u32,
    /// Do not call before this.
    next_try: f64,
}

/// One modem with its radio, and the neighbours reached on it.
#[derive(Debug)]
struct Port {
    radio: Radio,
    /// One entry per command the modem has not answered: true for a CONNECT.
    cmds: VecDeque<bool>,
    /// Bytes waiting in the modem, as far as we know.
    modem_buf: usize,
    /// `NARROW` or `WIDE`, from the modem's last CONNECTED.
    mode: String,
    tail: Option<Tail>,
    /// Until when modem data still belongs to a direct session that has ended.
    direct_tail: f64,
    /// Since when there has been no connection to the modem.
    down_since: Option<f64>,
    peers: BTreeMap<String, PeerState>,
}

/// Where a received frame came from.
struct Rx<'a> {
    modem: usize,
    peer: &'a str,
    /// In a session: answers can be written.
    live: bool,
}

pub struct Node {
    cfg: NodeConfig,
    out: Vec<Out>,
    rng: u32,
    prog_attached: bool,
    prog_calls: Vec<String>,
    prog_listen: bool,
    local: Local,
    /// The last `BUFFER n` sent to the program for its circuit.
    last_buffer: Option<usize>,
    /// One per modem, in the order of [`NodeConfig::modems`].
    ports: Vec<Port>,
    circuits: BTreeMap<CircuitId, Circuit>,
    next_circuit: u16,
}

impl Node {
    /// `seed` varies the backoff times and the first circuit number.
    /// Panics if the configuration names a modem that is not in its list.
    pub fn new(mut cfg: NodeConfig, seed: u32) -> Self {
        if cfg.modems.is_empty() {
            cfg.modems.push("modem".to_string());
        }
        // A modem that is not there would never come up: its neighbours could
        // not be reached, and nothing would say why.
        let used = cfg.nets.iter().flat_map(|n| n.neighbours.values().chain([&n.modem])).chain([&cfg.direct]);
        if let Some(m) = used.copied().find(|&m| m >= cfg.modems.len()) {
            panic!("NodeConfig names modem {m}, and there are {}", cfg.modems.len());
        }
        let ports = cfg
            .modems
            .iter()
            .map(|_| Port {
                radio: Radio::Down,
                cmds: VecDeque::new(),
                modem_buf: 0,
                mode: "NARROW".to_string(),
                tail: None,
                direct_tail: f64::NEG_INFINITY,
                down_since: None,
                peers: BTreeMap::new(),
            })
            .collect();
        Self {
            cfg,
            out: Vec::new(),
            rng: seed | 1,
            prog_attached: false,
            prog_calls: Vec::new(),
            prog_listen: false,
            local: Local::None,
            last_buffer: None,
            ports,
            circuits: BTreeMap::new(),
            next_circuit: (seed >> 8) as u16,
        }
    }

    /// Circuits this node still holds.
    pub fn circuits(&self) -> usize {
        self.circuits.len()
    }

    /// Everything to send and log since the last call, in order.
    pub fn take_output(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    pub fn input(&mut self, now: f64, input: In) {
        let modem = match &input {
            In::ModemUp(m) | In::ModemDown(m) | In::ModemLine(m, _) | In::ModemData(m, _) => Some(*m),
            _ => None,
        };
        if modem.is_some_and(|m| m >= self.ports.len()) {
            return;
        }
        match input {
            In::ProgLine(line) => self.prog_line(now, &line),
            In::ProgData(data) => self.prog_data(now, data),
            In::ProgClosed => {
                self.prog_attached = false;
                self.prog_abort(now, false);
            }
            In::ModemUp(m) => {
                self.modem_lost(m);
                self.ports[m].radio = Radio::Idle;
                self.send_mycall(m);
                self.modem_cmd(m, "LISTEN ON", false);
                self.radio_log(m, "modem connected".to_string());
            }
            In::ModemDown(m) => {
                self.modem_lost(m);
                self.radio_log(m, "modem connection lost".to_string());
            }
            In::ModemLine(m, line) => self.modem_line(now, m, line),
            In::ModemData(m, data) => self.modem_data(now, m, data),
        }
        self.step(now);
    }

    /// Run the timers. Call a few times a second.
    pub fn tick(&mut self, now: f64) {
        self.step(now);
    }

    fn step(&mut self, now: f64) {
        self.timers(now);
        self.circuits.retain(|_, c| !c.finished());
        for m in 0..self.ports.len() {
            self.pump(now, m);
            self.session_end(now, m);
            self.schedule(now, m);
        }
        self.report_buffer(false);
    }

    fn prog(&mut self, line: impl Into<String>) {
        self.out.push(Out::ProgLine(line.into()));
    }

    fn log(&mut self, line: String) {
        self.out.push(Out::Log(line));
    }

    /// A log line about one radio. It names the modem when there are several.
    fn radio_log(&mut self, m: usize, line: String) {
        if self.ports.len() > 1 {
            self.log(format!("[{}] {line}", self.cfg.modems[m]));
        } else {
            self.log(line);
        }
    }

    fn modem_cmd(&mut self, m: usize, line: impl Into<String>, connect: bool) {
        self.ports[m].cmds.push_back(connect);
        self.out.push(Out::ModemLine(m, line.into()));
    }

    /// 0 to 1 (xorshift).
    fn rand01(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        f64::from(self.rng) / f64::from(u32::MAX)
    }

    fn net(&self, name: &str) -> Option<&Net> {
        self.cfg.nets.iter().find(|n| n.name == name)
    }

    // ---- The local program -------------------------------------------------

    fn prog_line(&mut self, now: f64, line: &str) {
        self.prog_attached = true;
        let Ok(cmd) = host::parse_prog(line) else { return self.prog("WRONG") };
        match cmd {
            ProgCmd::MyCall(calls) => {
                if calls.contains(&self.cfg.node) {
                    self.log(format!("MYCALL refused: {} is this node's own call sign", self.cfg.node));
                    return self.prog("WRONG");
                }
                self.prog_calls = calls;
                self.prog("OK");
                let direct = self.cfg.direct;
                if !matches!(self.ports[direct].radio, Radio::Down) {
                    self.send_mycall(direct);
                }
            }
            ProgCmd::Listen(on) => {
                self.prog_listen = on;
                self.prog("OK");
            }
            ProgCmd::Connect { source, target, via } => {
                if !matches!(self.local, Local::None) {
                    return self.prog("WRONG");
                }
                self.prog("OK");
                self.prog_connect(now, source, target, via);
            }
            ProgCmd::Disconnect => {
                self.prog("OK");
                self.prog_disconnect(now);
            }
            ProgCmd::Abort => {
                self.prog("OK");
                self.prog_abort(now, true);
            }
            ProgCmd::Version => {
                self.prog("OK");
                self.prog(format!("VERSION {}", crate::VERSION));
            }
            ProgCmd::Ignored => self.prog("OK"),
        }
    }

    /// Every modem listens for the node's call sign; the one for direct calls
    /// also for the program's.
    fn send_mycall(&mut self, m: usize) {
        let mut line = format!("MYCALL {}", self.cfg.node);
        if m == self.cfg.direct {
            for call in &self.prog_calls {
                line.push(' ');
                line.push_str(call);
            }
        }
        self.modem_cmd(m, line, false);
    }

    fn prog_connect(&mut self, now: f64, source: String, target: String, via: Vec<String>) {
        let me = &self.cfg.node;
        // `VIA <net>` names the net. Without VIA, the first net that knows the
        // target behind another node. Anything else is a direct call.
        let named = match via.as_slice() {
            [name] => self.cfg.nets.iter().position(|n| n.name == *name),
            _ => None,
        };
        let net = named.or_else(|| {
            let known = |t: &Topology| t.station_node(&target).is_some_and(|node| node != me);
            self.cfg.nets.iter().position(|n| via.is_empty() && known(&n.topology))
        });
        match net {
            Some(i) => self.open_circuit(now, i, source, target),
            None => {
                let mut line = format!("CONNECT {source} {target}");
                if !via.is_empty() {
                    line.push_str(" VIA ");
                    line.push_str(&via.join(" "));
                }
                self.log(format!("direct call: {line}"));
                self.local = Local::DirectWait { line, source, target, since: now };
            }
        }
    }

    fn open_circuit(&mut self, now: f64, net: usize, source: String, target: String) {
        let me = self.cfg.node.clone();
        let net = &self.cfg.nets[net];
        let name = net.name.clone();
        let host = net.topology.station_node(&target).filter(|node| *node != me);
        let next = host.and_then(|node| net.topology.next_hop(&me, node, &[]));
        let Some((next, modem)) = next.map(|next| (next.to_string(), net.modem_for(next))) else {
            self.log(format!("{source} > {target}: no route in {name}"));
            return self.prog("DISCONNECTED");
        };
        let id = CircuitId { origin: me.clone(), n: self.next_circuit };
        self.next_circuit = self.next_circuit.wrapping_add(1);
        self.log(format!("circuit {id}: {source} > {target} in {name}, first hop {next}"));
        let mut down = End::to_peer(&next, modem, now);
        let open = Item::Open { net: name.clone(), source: source.clone(), target: target.clone(), visited: vec![me] };
        down.push(now, open);
        let ends = [End::new(Side::Local, now), down];
        self.circuits
            .insert(id.clone(), Circuit { id: id.clone(), net: name, source, target, ends, last_activity: now });
        self.local = Local::Circuit { id, state: LState::Opening, since: now };
        self.last_buffer = Some(0);
    }

    fn prog_disconnect(&mut self, now: f64) {
        match &mut self.local {
            Local::None => {}
            Local::Circuit { id, state, .. } if *state == LState::Open => {
                *state = LState::Closing;
                if let Some(c) = self.circuits.get_mut(id) {
                    if let Some(e) = c.local_end() {
                        c.ends[1 - e].push(now, Item::Close);
                        c.last_activity = now;
                    }
                }
            }
            Local::Circuit { state: LState::Closing, .. } => {}
            Local::Circuit { .. } | Local::DirectWait { .. } => self.prog_abort(now, true),
            Local::Direct => self.modem_cmd(self.cfg.direct, "DISCONNECT", false),
        }
    }

    /// End the program's session at once. `tell`: it is still there to hear it.
    fn prog_abort(&mut self, now: f64, tell: bool) {
        match std::mem::replace(&mut self.local, Local::None) {
            Local::None => {}
            Local::Circuit { id, .. } => {
                if let Some(c) = self.circuits.get_mut(&id) {
                    if let Some(e) = c.local_end() {
                        c.ends[e].finish();
                        c.ends[1 - e].abort(now, reason::ABORTED);
                    }
                }
                self.log(format!("circuit {id}: aborted by the program"));
                if tell {
                    self.prog("DISCONNECTED");
                }
            }
            Local::DirectWait { .. } => {
                if tell {
                    self.prog("DISCONNECTED");
                }
            }
            Local::Direct => {
                // The modem answers with DISCONNECTED, which ends it.
                self.local = Local::Direct;
                self.modem_cmd(self.cfg.direct, "ABORT", false);
            }
        }
    }

    fn prog_data(&mut self, now: f64, data: Vec<u8>) {
        match &self.local {
            Local::Circuit { id, state: LState::Open, .. } => {
                let id = id.clone();
                let Some(c) = self.circuits.get_mut(&id) else { return };
                let Some(e) = c.local_end() else { return };
                c.last_activity = now;
                let end = &mut c.ends[1 - e];
                for chunk in data.chunks(MAX_DATA) {
                    end.push(now, Item::Data(chunk.to_vec()));
                }
                if end.data_bytes > self.cfg.timers.max_queue {
                    self.log(format!("circuit {id}: queue full"));
                    self.break_circuit(now, &id, reason::OVERFLOW);
                } else {
                    self.report_buffer(true);
                }
            }
            Local::Direct if matches!(self.ports[self.cfg.direct].radio, Radio::Direct) => {
                self.out.push(Out::ModemData(self.cfg.direct, data));
            }
            // Not connected: dropped, as the modem does.
            _ => {}
        }
    }

    /// `BUFFER n` for the program's circuit: bytes the next hop has not taken yet.
    fn report_buffer(&mut self, force: bool) {
        let Local::Circuit { id, state: LState::Open | LState::Closing, .. } = &self.local else { return };
        let Some(c) = self.circuits.get(id) else { return };
        let Some(e) = c.local_end() else { return };
        let n = c.ends[1 - e].data_bytes;
        if force || self.last_buffer != Some(n) {
            self.last_buffer = Some(n);
            self.out.push(Out::ProgLine(format!("BUFFER {n}")));
        }
    }

    // ---- Circuits ----------------------------------------------------------

    /// The circuit is over for the local program.
    fn end_local(&mut self, id: &CircuitId) {
        if let Some(c) = self.circuits.get_mut(id) {
            if let Some(e) = c.local_end() {
                c.ends[e].finish();
            }
        }
        if matches!(&self.local, Local::Circuit { id: mine, .. } if mine == id) {
            self.local = Local::None;
            self.prog("DISCONNECTED");
        }
    }

    /// Break the circuit towards one end: a neighbour gets RESET, the program DISCONNECTED.
    fn break_end(&mut self, now: f64, id: &CircuitId, e: usize, reason: u8) {
        let Some(c) = self.circuits.get_mut(id) else { return };
        if c.ends[e].finished {
            return;
        }
        if c.ends[e].side == Side::Local {
            self.end_local(id);
        } else {
            c.ends[e].abort(now, reason);
        }
    }

    fn break_circuit(&mut self, now: f64, id: &CircuitId, reason: u8) {
        self.break_end(now, id, 0, reason);
        self.break_end(now, id, 1, reason);
        if let Some(c) = self.circuits.get_mut(id) {
            c.last_activity = now;
        }
    }

    /// Pass an item on to end `to` of its circuit.
    fn deliver(&mut self, now: f64, id: &CircuitId, to: usize, item: Item) {
        let Some(c) = self.circuits.get_mut(id) else { return };
        c.last_activity = now;
        // The program is told the speed of the radio its circuit leaves on.
        let mode = &self.ports[c.ends[1 - to].modem].mode;
        let end = &mut c.ends[to];
        if end.finished {
            return;
        }
        if end.side != Side::Local {
            end.push(now, item);
            if end.data_bytes > self.cfg.timers.max_queue {
                self.log(format!("circuit {id}: queue full"));
                self.break_circuit(now, id, reason::OVERFLOW);
            }
            return;
        }
        if !matches!(&self.local, Local::Circuit { id: mine, .. } if mine == id) {
            return;
        }
        match item {
            Item::Accept => {
                if let Local::Circuit { state, .. } = &mut self.local {
                    if *state == LState::Opening {
                        *state = LState::Open;
                        let line = format!("CONNECTED {} {} {mode}", c.source, c.target);
                        self.out.push(Out::ProgLine(line));
                        self.out.push(Out::Log(format!("circuit {id}: connected")));
                    }
                }
            }
            Item::Data(d) => self.out.push(Out::ProgData(d)),
            Item::Close => {
                self.log(format!("circuit {id}: closed by the other station"));
                self.end_local(id);
            }
            Item::Open { .. } => {}
        }
    }

    /// An OPEN for a circuit we do not know: we are a relay for it, or its end.
    fn open_arrived(&mut self, now: f64, rx: &Rx, id: CircuitId, open: Item) {
        let Item::Open { net, source, target, mut visited } = open else { return };
        let me = self.cfg.node.clone();
        let peer = rx.peer;
        // The way back is the radio the OPEN came in on, whatever our map says.
        let mut up = End::to_peer(peer, rx.modem, now);
        up.recv_next = 1;
        let host = self.net(&net).and_then(|n| n.topology.station_node(&target)).map(str::to_string);
        let down = if host.as_deref() == Some(me.as_str()) {
            let free = self.prog_attached && self.prog_listen && matches!(self.local, Local::None);
            if free && self.prog_calls.contains(&target) {
                self.log(format!("circuit {id}: {source} > {target}, accepted"));
                up.push(now, Item::Accept);
                self.local = Local::Circuit { id: id.clone(), state: LState::Open, since: now };
                self.last_buffer = Some(0);
                self.prog("PENDING");
                self.prog(format!("CONNECTED {source} {target} {}", self.ports[rx.modem].mode));
                End::new(Side::Local, now)
            } else {
                self.log(format!(
                    "circuit {id}: {source} > {target}, refused (the program is not listening or is busy)"
                ));
                up.abort(now, reason::REFUSED);
                End::nobody(now)
            }
        } else {
            let next = match (&host, self.net(&net)) {
                (Some(node), Some(n)) if visited.len() < MAX_VISITED => {
                    n.topology.next_hop(&me, node, &visited).map(|next| (next.to_string(), n.modem_for(next)))
                }
                _ => None,
            };
            match next {
                Some((next, modem)) => {
                    self.log(format!("circuit {id}: {source} > {target}, relaying from {peer} to {next}"));
                    let mut down = End::to_peer(&next, modem, now);
                    visited.push(me);
                    let open = Item::Open { net: net.clone(), source: source.clone(), target: target.clone(), visited };
                    down.push(now, open);
                    down
                }
                None => {
                    self.log(format!("circuit {id}: {source} > {target}, no route from here"));
                    up.abort(now, reason::NO_ROUTE);
                    End::nobody(now)
                }
            }
        };
        self.circuits.insert(id.clone(), Circuit { id, net, source, target, ends: [up, down], last_activity: now });
    }

    /// Calls to `peer` on modem `m` keep failing: circuits that have not started
    /// through it try another way.
    fn reroute(&mut self, now: f64, m: usize, peer: &str) {
        let me = self.cfg.node.clone();
        let mut dead = Vec::new();
        for (id, c) in self.circuits.iter_mut() {
            let end = &mut c.ends[1];
            if !end.is_link(m, peer) || end.ever_sent || end.finished {
                continue;
            }
            let Some(Item::Open { visited, .. }) = end.first_unacked() else { continue };
            let mut avoid = visited.clone();
            end.tried.push(peer.to_string());
            avoid.extend(end.tried.iter().cloned());
            let net = self.cfg.nets.iter().find(|n| n.name == c.net);
            let host = net.and_then(|n| n.topology.station_node(&c.target));
            let next = host.and_then(|node| net.and_then(|n| n.topology.next_hop(&me, node, &avoid)));
            match next.zip(net) {
                Some((next, net)) => {
                    self.out.push(Out::Log(format!("circuit {id}: {peer} does not answer, trying {next}")));
                    end.side = Side::Peer(next.to_string());
                    end.modem = net.modem_for(next);
                    end.progress_at = now;
                }
                None => dead.push(id.clone()),
            }
        }
        for id in dead {
            self.log(format!("circuit {id}: {peer} does not answer and there is no other way"));
            if let Some(c) = self.circuits.get_mut(&id) {
                c.ends[1].finish();
            }
            self.break_end(now, &id, 0, reason::NO_ROUTE);
        }
    }

    // ---- Frames from a neighbour -------------------------------------------

    /// Take whole frames out of `buf`. False: the bytes are not our protocol.
    fn parse_frames(&mut self, now: f64, rx: &Rx, buf: &mut Vec<u8>) -> bool {
        let mut pos = 0;
        let mut acks = BTreeSet::new();
        let mut ok = true;
        while ok {
            match frame::decode(&buf[pos..]) {
                Ok(Some((f, n))) => {
                    pos += n;
                    ok = self.on_frame(now, rx, f, &mut acks);
                }
                Ok(None) => break,
                Err(_) => ok = false,
            }
        }
        buf.drain(..pos);
        if rx.live && ok {
            let mut bytes = Vec::new();
            for id in acks {
                let end = self.circuits.get(&id).and_then(|c| c.end_of(rx.modem, rx.peer).map(|e| &c.ends[e]));
                if let Some(end) = end {
                    frame::encode(&mut bytes, &Frame::Ack { id, seq: end.recv_next });
                }
            }
            self.send_bytes(now, rx.modem, bytes);
        }
        ok
    }

    fn on_frame(&mut self, now: f64, rx: &Rx, f: Frame, acks: &mut BTreeSet<CircuitId>) -> bool {
        if let (true, Radio::Link(s)) = (rx.live, &mut self.ports[rx.modem].radio) {
            s.last_activity = now;
            match &f {
                Frame::Hello { version, node } => {
                    s.hello_rx = *version == PROTOCOL_VERSION && node == &s.peer;
                    return s.hello_rx;
                }
                // Nothing counts before HELLO.
                _ if !s.hello_rx => return false,
                Frame::Idle => s.peer_idle = true,
                Frame::Item { .. } => s.peer_idle = false,
                _ => {}
            }
        }
        match f {
            Frame::Hello { .. } | Frame::Idle | Frame::Unknown(_) => {}
            Frame::Ack { id, seq } => self.on_ack(now, rx, &id, seq),
            Frame::Reset { id, reason } => {
                self.on_reset(now, rx, &id, reason);
                if rx.live {
                    self.write_frame(now, rx.modem, &Frame::Ack { id, seq: RESET_ACK });
                }
            }
            Frame::Item { id, seq, item } => self.on_item(now, rx, id, seq, item, acks),
        }
        true
    }

    fn on_item(&mut self, now: f64, rx: &Rx, id: CircuitId, seq: u32, item: Item, acks: &mut BTreeSet<CircuitId>) {
        let Some(c) = self.circuits.get_mut(&id) else {
            if seq == 0 && matches!(item, Item::Open { .. }) {
                self.open_arrived(now, rx, id.clone(), item);
                acks.insert(id);
            } else if rx.live {
                // We lost the circuit (a restart, or it was broken here long ago).
                self.write_frame(now, rx.modem, &Frame::Reset { id, reason: reason::GONE });
            }
            return;
        };
        // A frame from a node that is not on this circuit here: ignored.
        let Some(e) = c.end_of(rx.modem, rx.peer) else { return };
        // Acknowledge again whatever happens, so the sender can let go.
        acks.insert(id.clone());
        let end = &mut c.ends[e];
        if end.finished || seq != end.recv_next {
            return;
        }
        end.recv_next += 1;
        c.last_activity = now;
        match item {
            Item::Open { .. } => {}
            Item::Close => {
                end.finish();
                self.deliver(now, &id, 1 - e, Item::Close);
            }
            other => self.deliver(now, &id, 1 - e, other),
        }
    }

    fn on_ack(&mut self, now: f64, rx: &Rx, id: &CircuitId, seq: u32) {
        let Some(c) = self.circuits.get_mut(id) else { return };
        let Some(e) = c.end_of(rx.modem, rx.peer) else { return };
        // A queue that drains is a circuit in use, also when nothing new is queued.
        c.last_activity = now;
        let end = &mut c.ends[e];
        if seq == RESET_ACK {
            if end.reset.is_some() {
                end.finish();
            }
            return;
        }
        if end.ack(now, seq) {
            // Our CLOSE has arrived: the circuit is over on this side, and for
            // the program that asked for it.
            end.finish();
            self.log(format!("circuit {id}: closed"));
            self.end_local(id);
        }
    }

    fn on_reset(&mut self, now: f64, rx: &Rx, id: &CircuitId, reason: u8) {
        let peer = rx.peer;
        let Some(c) = self.circuits.get_mut(id) else { return };
        let Some(e) = c.end_of(rx.modem, peer) else { return };
        if c.ends[e].finished {
            return;
        }
        c.ends[e].finish();
        self.log(format!("circuit {id}: reset by {peer} ({})", reason::text(reason)));
        self.break_end(now, id, 1 - e, reason);
    }

    // ---- The modems --------------------------------------------------------

    fn modem_lost(&mut self, m: usize) {
        let port = &mut self.ports[m];
        let was = std::mem::replace(&mut port.radio, Radio::Down);
        port.cmds.clear();
        port.tail = None;
        port.modem_buf = 0;
        if matches!(was, Radio::Direct | Radio::DirectCalling { .. }) {
            self.local = Local::None;
            self.prog("DISCONNECTED");
        }
    }

    fn modem_line(&mut self, now: f64, m: usize, line: String) {
        match host::parse_modem(&line) {
            ModemMsg::Ok => {
                self.ports[m].cmds.pop_front();
            }
            ModemMsg::Wrong => {
                if self.ports[m].cmds.pop_front() == Some(true) {
                    self.connect_refused(now, m);
                }
            }
            // We announce a direct call to the program ourselves, at CONNECTED.
            ModemMsg::Pending | ModemMsg::CancelPending => {}
            ModemMsg::Connected { source, destination, mode } => {
                self.ports[m].mode = mode;
                self.connected(now, m, source, destination);
            }
            ModemMsg::Disconnected => self.disconnected(now, m),
            ModemMsg::Buffer(n) => {
                let port = &mut self.ports[m];
                match &mut port.radio {
                    Radio::Direct => self.out.push(Out::ProgLine(line)),
                    Radio::Link(s) => {
                        if n != port.modem_buf {
                            s.last_activity = now;
                        }
                        port.modem_buf = n;
                    }
                    _ => {}
                }
            }
            // The program has one radio as far as it knows: the one for direct calls.
            ModemMsg::Other if m == self.cfg.direct => self.out.push(Out::ProgLine(line)),
            ModemMsg::Other => {}
        }
    }

    /// The modem answered WRONG to a CONNECT.
    fn connect_refused(&mut self, now: f64, m: usize) {
        match std::mem::replace(&mut self.ports[m].radio, Radio::Idle) {
            Radio::Calling { peer } => self.call_failed(now, m, &peer),
            Radio::DirectCalling { .. } => {
                self.local = Local::None;
                self.prog("DISCONNECTED");
            }
            // An incoming session came first; it stays.
            other => self.ports[m].radio = other,
        }
    }

    fn connected(&mut self, now: f64, m: usize, source: String, destination: String) {
        if matches!(self.ports[m].radio, Radio::Link(_) | Radio::Direct | Radio::Down) {
            return;
        }
        let me = self.cfg.node.clone();
        self.ports[m].direct_tail = f64::NEG_INFINITY;
        match std::mem::replace(&mut self.ports[m].radio, Radio::Idle) {
            Radio::Calling { peer } if source == me && destination == peer => return self.start_session(now, m, peer),
            Radio::DirectCalling { source: s, target: t } if source == s && destination == t => {
                self.ports[m].radio = Radio::Direct;
                let line = format!("CONNECTED {source} {destination} {}", self.ports[m].mode);
                return self.prog(line);
            }
            Radio::DirectCalling { .. } => {
                // Someone called us before our own call went out.
                self.local = Local::None;
                self.prog("DISCONNECTED");
            }
            _ => {}
        }
        if destination == me {
            self.start_session(now, m, source);
        } else if m == self.cfg.direct
            && self.prog_attached
            && self.prog_listen
            && matches!(self.local, Local::None)
            && self.prog_calls.contains(&destination)
        {
            self.radio_log(m, format!("direct session: {source} > {destination}"));
            self.local = Local::Direct;
            self.ports[m].radio = Radio::Direct;
            self.prog("PENDING");
            let line = format!("CONNECTED {source} {destination} {}", self.ports[m].mode);
            self.prog(line);
        } else {
            self.radio_log(m, format!("{source} called {destination}: nobody here to take it"));
            self.ports[m].radio = Radio::Closing;
            self.modem_cmd(m, "ABORT", false);
        }
    }

    fn disconnected(&mut self, now: f64, m: usize) {
        match std::mem::replace(&mut self.ports[m].radio, Radio::Idle) {
            Radio::Down => self.ports[m].radio = Radio::Down,
            Radio::Idle | Radio::Closing => {}
            Radio::Calling { peer } => self.call_failed(now, m, &peer),
            Radio::Link(s) => self.session_over(now, m, s),
            Radio::DirectCalling { .. } | Radio::Direct => {
                // The session's last bytes may still be on their way from the data port.
                self.ports[m].direct_tail = now + TAIL_S;
                self.local = Local::None;
                self.prog("DISCONNECTED");
            }
        }
    }

    fn call_failed(&mut self, now: f64, m: usize, peer: &str) {
        let r = self.rand01();
        let p = self.ports[m].peers.entry(peer.to_string()).or_default();
        p.fails += 1;
        let fails = p.fails;
        let wait = self.cfg.timers.backoff_s * f64::from(1u32 << (fails - 1).min(3)) * (1.0 + r);
        p.next_try = now + wait;
        self.radio_log(m, format!("no answer from {peer} ({fails} in a row); next call in {wait:.0} s"));
        if fails >= self.cfg.timers.reroute_after {
            self.reroute(now, m, peer);
        }
    }

    fn start_session(&mut self, now: f64, m: usize, peer: String) {
        self.ports[m].tail = None;
        self.ports[m].modem_buf = 0;
        for c in self.circuits.values_mut() {
            for end in c.ends.iter_mut().filter(|e| e.is_link(m, &peer)) {
                end.new_session();
            }
        }
        self.radio_log(m, format!("link session with {peer}"));
        self.ports[m].radio = Radio::Link(Session {
            peer,
            since: now,
            hello_rx: false,
            rx: Vec::new(),
            idle_sent: false,
            peer_idle: false,
            last_activity: now,
            closing: None,
            aborted: false,
        });
        self.write_frame(now, m, &Frame::Hello { version: PROTOCOL_VERSION, node: self.cfg.node.clone() });
    }

    fn session_over(&mut self, now: f64, m: usize, s: Session) {
        let peer = s.peer;
        // Frames of this session may still be on their way from the data port.
        self.ports[m].tail = Some(Tail { peer: peer.clone(), rx: s.rx, until: now + TAIL_S });
        if !s.hello_rx {
            self.radio_log(m, format!("link session with {peer} ended before its HELLO"));
            return self.call_failed(now, m, &peer);
        }
        self.radio_log(m, format!("link session with {peer} over"));
        // The neighbour left while we were still at it: it has something to do
        // elsewhere, or the link dropped. Calling again at once would only
        // disturb it.
        let left_us = s.closing.is_none() && now - s.last_activity < self.cfg.timers.linger_s;
        let wait = if left_us { self.cfg.timers.yield_s * (1.0 + self.rand01()) } else { 0.0 };
        let p = self.ports[m].peers.entry(peer).or_default();
        p.fails = 0;
        p.next_try = now + wait;
    }

    fn modem_data(&mut self, now: f64, m: usize, data: Vec<u8>) {
        let port = &mut self.ports[m];
        match &mut port.radio {
            Radio::Direct => self.out.push(Out::ProgData(data)),
            Radio::Link(s) => {
                let peer = s.peer.clone();
                let mut buf = std::mem::take(&mut s.rx);
                buf.extend_from_slice(&data);
                let ok = self.parse_frames(now, &Rx { modem: m, peer: &peer, live: true }, &mut buf);
                let Radio::Link(s) = &mut self.ports[m].radio else { return };
                s.rx = buf;
                if !ok && s.closing.is_none() {
                    s.closing = Some(now);
                    s.aborted = true;
                    self.radio_log(m, format!("{peer} does not speak our protocol; session aborted"));
                    self.modem_cmd(m, "ABORT", false);
                }
            }
            _ if now <= port.direct_tail => self.out.push(Out::ProgData(data)),
            _ => {
                let Some(mut tail) = port.tail.take() else { return };
                tail.rx.extend_from_slice(&data);
                if self.parse_frames(now, &Rx { modem: m, peer: &tail.peer, live: false }, &mut tail.rx) {
                    self.ports[m].tail = Some(tail);
                }
            }
        }
    }

    fn write_frame(&mut self, now: f64, m: usize, frame: &Frame) {
        let mut bytes = Vec::new();
        frame::encode(&mut bytes, frame);
        self.send_bytes(now, m, bytes);
    }

    fn send_bytes(&mut self, now: f64, m: usize, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let port = &mut self.ports[m];
        if let Radio::Link(s) = &mut port.radio {
            s.last_activity = now;
        }
        port.modem_buf += bytes.len();
        self.out.push(Out::ModemData(m, bytes));
    }

    /// In a link session on modem `m`: write what is queued for the neighbour,
    /// as far as the modem has room, and say so when there is nothing more.
    fn pump(&mut self, now: f64, m: usize) {
        let port = &self.ports[m];
        let Radio::Link(s) = &port.radio else { return };
        if s.closing.is_some() {
            return;
        }
        let peer = s.peer.clone();
        let modem_buf = port.modem_buf;
        let mut bytes = Vec::new();
        // One item per circuit in turn, so that no circuit waits for another's bulk.
        loop {
            let mut wrote = false;
            for (id, c) in self.circuits.iter_mut() {
                for end in c.ends.iter_mut().filter(|e| e.is_link(m, &peer)) {
                    if let Some(reason) = end.take_reset() {
                        frame::encode(&mut bytes, &Frame::Reset { id: id.clone(), reason });
                        wrote = true;
                    } else if modem_buf + bytes.len() < WINDOW {
                        if let Some((seq, item)) = end.take_unsent() {
                            frame::encode_item(&mut bytes, id, seq, item);
                            wrote = true;
                        }
                    }
                }
            }
            if !wrote {
                break;
            }
        }
        let unsent = self.circuits.values().any(|c| c.ends.iter().any(|e| e.is_link(m, &peer) && e.unsent()));
        let Radio::Link(s) = &mut self.ports[m].radio else { return };
        if !bytes.is_empty() {
            s.idle_sent = false;
        }
        if !unsent && !s.idle_sent {
            frame::encode(&mut bytes, &Frame::Idle);
            s.idle_sent = true;
        }
        self.send_bytes(now, m, bytes);
    }

    /// Decide whether the link session on modem `m` should end.
    fn session_end(&mut self, now: f64, m: usize) {
        let t = &self.cfg.timers;
        let port = &self.ports[m];
        let Radio::Link(s) = &port.radio else { return };
        let peer = &s.peer;
        let mut abort = false;
        let why = if let Some(at) = s.closing {
            abort = true;
            (now - at >= CLOSING_GUARD_S && !s.aborted).then_some("the modem did not close it")
        } else if !s.hello_rx {
            abort = true;
            (now - s.since >= t.hello_s).then_some("no HELLO")
        } else {
            // Only this radio's own neighbours count: traffic for a neighbour on
            // another modem does not need this one. And of those elsewhere, only
            // a neighbour that may be called now is a reason to leave.
            let callable = |e: &End| e.peer().is_some_and(|p| port.peers.get(p).is_none_or(|s| now >= s.next_try));
            let pending = |here: bool| {
                let wanted = |e: &End| e.modem == m && e.pending() && e.is_peer(peer) == here && (here || callable(e));
                self.circuits.values().flat_map(|c| &c.ends).any(wanted)
            };
            let done = s.idle_sent && s.peer_idle && !pending(true);
            let direct = m == self.cfg.direct && matches!(self.local, Local::DirectWait { .. });
            let wanted = direct || pending(false);
            let quiet = now - s.last_activity;
            if done && wanted {
                Some("traffic for another station")
            } else if done && quiet >= t.linger_s {
                Some("nothing more to carry")
            } else if quiet >= t.quiet_s {
                Some("nothing moves")
            } else {
                None
            }
        };
        let Some(why) = why else { return };
        let line = format!("ending the session with {peer}: {why}");
        let Radio::Link(s) = &mut self.ports[m].radio else { return };
        s.closing = Some(now);
        s.aborted = abort;
        self.radio_log(m, line);
        self.modem_cmd(m, if abort { "ABORT" } else { "DISCONNECT" }, false);
    }

    /// With the radio of modem `m` free: start the program's direct call, or
    /// call the neighbour on this modem whose frames have waited longest.
    fn schedule(&mut self, now: f64, m: usize) {
        if !matches!(self.ports[m].radio, Radio::Idle) {
            return;
        }
        if let (true, Local::DirectWait { line, source, target, .. }) = (m == self.cfg.direct, &self.local) {
            let line = line.clone();
            self.ports[m].radio = Radio::DirectCalling { source: source.clone(), target: target.clone() };
            self.local = Local::Direct;
            return self.modem_cmd(m, line, true);
        }
        let peers = &self.ports[m].peers;
        let mut best: Option<(f64, &str)> = None;
        for end in self.circuits.values().flat_map(|c| &c.ends).filter(|e| e.modem == m && e.pending()) {
            let Some(peer) = end.peer() else { continue };
            let allowed = peers.get(peer).is_none_or(|p| now >= p.next_try);
            if allowed && best.is_none_or(|(t, _)| end.progress_at < t) {
                best = Some((end.progress_at, peer));
            }
        }
        if let Some((_, peer)) = best {
            let peer = peer.to_string();
            self.modem_cmd(m, format!("CONNECT {} {peer}", self.cfg.node), true);
            self.ports[m].radio = Radio::Calling { peer };
        }
    }

    /// Modem `m` has been away for a while: circuits that have not started
    /// through its neighbours leave on a modem that is there, if a path starts
    /// on one. The others wait for it.
    ///
    /// It is the radio that is missing, not the neighbour: the neighbour stays
    /// a node the new path may pass or end at, and it is not given up on, so
    /// the circuit can come back to it.
    fn leave_modem(&mut self, now: f64, m: usize) {
        let me = &self.cfg.node;
        for (id, c) in self.circuits.iter_mut() {
            let end = &mut c.ends[1];
            if end.modem != m || end.ever_sent || end.finished {
                continue;
            }
            let Some(Item::Open { visited, .. }) = end.first_unacked() else { continue };
            let mut avoid = visited.clone();
            avoid.extend(end.tried.iter().cloned());
            let Some(net) = self.cfg.nets.iter().find(|n| n.name == c.net) else { continue };
            let Some(host) = net.topology.station_node(&c.target) else { continue };
            let there = |n: &str| !matches!(self.ports[net.modem_for(n)].radio, Radio::Down);
            let Some(next) = net.topology.next_hop_where(me, host, &avoid, there) else { continue };
            let peer = end.peer().unwrap_or_default();
            self.out.push(Out::Log(format!("circuit {id}: no modem for {peer}, trying {next}")));
            end.side = Side::Peer(next.to_string());
            end.modem = net.modem_for(next);
            end.progress_at = now;
        }
    }

    fn timers(&mut self, now: f64) {
        let t = self.cfg.timers.clone();
        for m in 0..self.ports.len() {
            let port = &mut self.ports[m];
            if port.tail.as_ref().is_some_and(|tail| now > tail.until) {
                port.tail = None;
            }
            if !matches!(port.radio, Radio::Down) {
                port.down_since = None;
            } else if now - *port.down_since.get_or_insert(now) >= t.backoff_s * f64::from(t.reroute_after) {
                self.leave_modem(now, m);
            }
        }
        match &self.local {
            Local::Circuit { id, state: LState::Opening, since } if now - since >= t.setup_s => {
                let id = id.clone();
                self.log(format!("circuit {id}: no answer in {:.0} s", t.setup_s));
                self.break_circuit(now, &id, reason::STALLED);
            }
            Local::DirectWait { since, .. } if now - since >= t.direct_wait_s => {
                self.log("direct call: the radio did not come free".to_string());
                self.local = Local::None;
                self.prog("DISCONNECTED");
            }
            _ => {}
        }
        let mut idle = Vec::new();
        let mut stalled = Vec::new();
        for (id, c) in &self.circuits {
            if now - c.last_activity >= t.idle_s {
                idle.push(id.clone());
            }
            for (e, end) in c.ends.iter().enumerate() {
                if end.pending() && now - end.progress_at >= t.stall_s {
                    stalled.push((id.clone(), e));
                }
            }
        }
        for id in idle {
            self.log(format!("circuit {id}: nothing moved for {:.0} s", t.idle_s));
            self.break_circuit(now, &id, reason::IDLE);
        }
        for (id, e) in stalled {
            // That neighbour is out of reach: give up on it and tell the other side.
            let Some(c) = self.circuits.get_mut(&id) else { continue };
            let peer = c.ends[e].peer().unwrap_or_default().to_string();
            c.ends[e].finish();
            self.log(format!("circuit {id}: {peer} took nothing for {:.0} s", t.stall_s));
            self.break_end(now, &id, 1 - e, reason::STALLED);
        }
    }
}
