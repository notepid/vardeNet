//! Several nodes on a pretend radio channel, in simulated time.
//!
//! `Air` stands in for the modems' host interface: one session per station,
//! `OK`/`WRONG`, `CONNECTED`, `DISCONNECTED`, `BUFFER`, a byte rate, who hears
//! whom, calls to a busy station that fail, and sessions cut on purpose. It is
//! not a model of the radio link itself; tests/simpair.rs uses real modems.
//!
//! A node may have a second modem. It is one more entry in the same lists as
//! the stations, so that an index names a radio everywhere; `owner` says which
//! node it belongs to.

use std::collections::{BTreeMap, VecDeque};
use vardenet::node::{In, Net, Node, NodeConfig, Out, Timers};
use vardenet::topology::Topology;

/// Simulated seconds per step.
const DT: f64 = 0.1;
/// Bytes a session carries per step in each direction (400 bytes per second).
const RATE: usize = 40;
/// A call is answered this long after it starts, if the called station is free.
const SETUP_S: f64 = 3.0;
/// A call that nobody answers fails after this long.
const GIVE_UP_S: f64 = 17.0;

const NET: &str = "TESTNET";

enum MState {
    Idle,
    Calling { source: String, target: String, next_try: f64, give_up: f64 },
    Session { peer: usize, queue: VecDeque<u8>, closing: bool },
}

/// What a modem tells its host.
enum Ev {
    Line(String),
    Data(Vec<u8>),
}

struct Modem {
    calls: Vec<String>,
    listen: bool,
    state: MState,
    to_host: Vec<Ev>,
}

impl Modem {
    fn new() -> Self {
        Modem { calls: Vec::new(), listen: false, state: MState::Idle, to_host: Vec::new() }
    }

    fn line(&mut self, line: impl Into<String>) {
        self.to_host.push(Ev::Line(line.into()));
    }
}

/// One net of a [`World`].
struct NetSpec<'a> {
    name: &'a str,
    links: &'a [&'a str],
    stations: &'a [(&'a str, &'a str)],
    /// A node, and the neighbours it reaches on its second radio in this net.
    second: &'a [(&'a str, &'a [&'a str])],
}

struct World {
    now: f64,
    names: Vec<String>,
    /// `None`: a plain station, a modem with the test as its program; or a
    /// node's second radio.
    nodes: Vec<Option<Node>>,
    modems: Vec<Modem>,
    /// The station each modem belongs to, and which of its modems it is.
    owner: Vec<(usize, usize)>,
    hears: Vec<Vec<bool>>,
    /// What each station's program has received.
    lines: Vec<Vec<String>>,
    data: Vec<Vec<u8>>,
    log: Vec<String>,
    /// Sessions set up so far.
    sessions: usize,
    /// The last bytes of a session reach the host after its DISCONNECTED line.
    late_data: bool,
}

fn timers() -> Timers {
    Timers::default()
}

impl World {
    /// Nodes and who hears whom come from `links`; `stations` as in a net file.
    fn new(links: &[&str], stations: &[(&str, &str)], timers: Timers) -> Self {
        Self::build(&[NetSpec { name: NET, links, stations, second: &[] }], &[], timers)
    }

    /// One net in which some nodes reach some neighbours on a second radio.
    fn two_radios(links: &[&str], stations: &[(&str, &str)], second: &[(&str, &[&str])], timers: Timers) -> Self {
        Self::build(&[NetSpec { name: NET, links, stations, second }], &[], timers)
    }

    /// Every node is in the nets that name it. A node has two modems, "vhf" and
    /// "uhf", if a net gives it neighbours on the second one, or if it is in
    /// `direct_on_second`: its direct calls are then on "uhf". Two nodes hear
    /// each other on the radios they use for each other.
    fn build(specs: &[NetSpec], direct_on_second: &[&str], timers: Timers) -> Self {
        let mut names: Vec<String> = Vec::new();
        let mut nets = Vec::new();
        for spec in specs {
            let links: Vec<String> = spec.links.iter().map(|s| s.to_string()).collect();
            let stations = spec.stations.iter().map(|(s, n)| (s.to_string(), n.to_string())).collect();
            let topology = Topology::new(&links, &stations).unwrap();
            for node in topology.nodes() {
                if !names.contains(node) {
                    names.push(node.clone());
                }
            }
            nets.push(topology);
        }
        let n = names.len();
        let index = |name: &str| names.iter().position(|x| x == name).unwrap_or_else(|| panic!("no node {name}"));
        // The radio `node` uses for `neighbour` in net `k`: 0 or 1.
        let port = |k: usize, node: &str, neighbour: &str| {
            usize::from(specs[k].second.iter().any(|(x, on)| *x == node && on.contains(&neighbour)))
        };
        let two = |node: &str| {
            direct_on_second.contains(&node) || specs.iter().any(|s| s.second.iter().any(|(x, _)| *x == node))
        };
        // The second radios come after the nodes.
        let mut second = BTreeMap::new();
        let mut owner: Vec<(usize, usize)> = (0..n).map(|i| (i, 0)).collect();
        for (i, name) in names.iter().enumerate() {
            if two(name) {
                second.insert(i, owner.len());
                owner.push((i, 1));
            }
        }
        let total = owner.len();
        let mut w = World {
            now: 0.0,
            nodes: Vec::new(),
            modems: (0..total).map(|_| Modem::new()).collect(),
            hears: vec![vec![false; total]; total],
            lines: vec![Vec::new(); total],
            data: vec![Vec::new(); total],
            log: Vec::new(),
            sessions: 0,
            late_data: false,
            names: names.clone(),
            owner,
        };
        for i in 0..n {
            let me = names[i].as_str();
            let mut cfg = NodeConfig::single(me, Vec::new(), timers.clone());
            if two(me) {
                cfg.modems = vec!["vhf".to_string(), "uhf".to_string()];
                cfg.direct = usize::from(direct_on_second.contains(&me));
            }
            for (k, topology) in nets.iter().enumerate().filter(|(_, t)| t.has_node(me)) {
                let mut net = Net::new(specs[k].name, topology.clone());
                for neighbour in topology.neighbours(me) {
                    let j = index(neighbour);
                    let mine = if port(k, me, neighbour) == 1 { second[&i] } else { i };
                    let theirs = if port(k, neighbour, me) == 1 { second[&j] } else { j };
                    w.hears[mine][theirs] = true;
                    if port(k, me, neighbour) == 1 {
                        net.neighbours.insert(neighbour.to_string(), 1);
                    }
                }
                cfg.nets.push(net);
            }
            let ports = cfg.modems.len();
            let mut node = Node::new(cfg, 1000 * (i as u32 + 1) + 7);
            for m in 0..ports {
                node.input(0.0, In::ModemUp(m));
            }
            w.nodes.push(Some(node));
        }
        for name in &names[..] {
            if two(name) {
                w.names.push(format!("{name}/uhf"));
                w.nodes.push(None);
            }
        }
        w.settle();
        w
    }

    /// The second radio of node `i`.
    fn uhf(&self, i: usize) -> usize {
        self.owner.iter().position(|&o| o == (i, 1)).unwrap_or_else(|| panic!("{} has one radio", self.names[i]))
    }

    /// A station that is not a VardeNet node. Returns its index.
    fn add_plain(&mut self, call: &str, hears: &[usize]) -> usize {
        let i = self.names.len();
        self.names.push(call.to_string());
        self.nodes.push(None);
        self.modems.push(Modem::new());
        self.owner.push((i, 0));
        self.lines.push(Vec::new());
        self.data.push(Vec::new());
        for row in &mut self.hears {
            row.push(false);
        }
        self.hears.push(vec![false; i + 1]);
        for &j in hears {
            self.join(i, j);
        }
        self.modem_line(i, &format!("MYCALL {call}"));
        self.modem_line(i, "LISTEN ON");
        i
    }

    fn index(&self, name: &str) -> usize {
        self.names.iter().position(|n| n == name).unwrap_or_else(|| panic!("no station {name}"))
    }

    fn join(&mut self, i: usize, j: usize) {
        self.hears[i][j] = true;
        self.hears[j][i] = true;
    }

    /// The two stations no longer hear each other; a session between them drops.
    fn cut(&mut self, i: usize, j: usize) {
        self.hears[i][j] = false;
        self.hears[j][i] = false;
        if matches!(self.modems[i].state, MState::Session { peer, .. } if peer == j) {
            self.end_session(i);
        }
        self.settle();
    }

    /// Whatever session station `i` is in drops, as when the link is lost.
    fn drop_session(&mut self, i: usize) -> bool {
        let in_session = matches!(self.modems[i].state, MState::Session { .. });
        if in_session {
            self.end_session(i);
            self.settle();
        }
        in_session
    }

    fn end_session(&mut self, i: usize) {
        let MState::Session { peer, .. } = std::mem::replace(&mut self.modems[i].state, MState::Idle) else { return };
        self.modems[peer].state = MState::Idle;
        self.modems[i].line("DISCONNECTED");
        self.modems[peer].line("DISCONNECTED");
    }

    // ---- The modem's host interface ---------------------------------------

    fn modem_line(&mut self, i: usize, line: &str) {
        let now = self.now;
        let words: Vec<String> = line.split_whitespace().map(str::to_ascii_uppercase).collect();
        let m = &mut self.modems[i];
        match words[0].as_str() {
            "MYCALL" => {
                assert!(words.len() <= 6, "the modem takes five call signs: {line}");
                m.calls = words[1..].to_vec();
                m.line("OK");
            }
            "LISTEN" => {
                m.listen = words[1] == "ON";
                m.line("OK");
            }
            "CONNECT" => {
                if matches!(m.state, MState::Idle) {
                    m.state = MState::Calling {
                        source: words[1].clone(),
                        target: words[2].clone(),
                        next_try: now + SETUP_S,
                        give_up: now + GIVE_UP_S,
                    };
                    m.line("OK");
                } else {
                    m.line("WRONG");
                }
            }
            "DISCONNECT" => {
                m.line("OK");
                match &mut m.state {
                    MState::Session { closing, .. } => *closing = true,
                    MState::Calling { .. } => {
                        m.state = MState::Idle;
                        m.line("DISCONNECTED");
                    }
                    MState::Idle => {}
                }
            }
            "ABORT" => {
                m.line("OK");
                match m.state {
                    MState::Session { .. } => self.end_session(i),
                    MState::Calling { .. } => {
                        m.state = MState::Idle;
                        m.line("DISCONNECTED");
                    }
                    MState::Idle => {}
                }
            }
            other => panic!("{}: unexpected modem command {other}", self.names[i]),
        }
    }

    fn modem_data(&mut self, i: usize, data: &[u8]) {
        let m = &mut self.modems[i];
        // Not connected: dropped.
        if let MState::Session { queue, .. } = &mut m.state {
            queue.extend(data);
            let n = queue.len();
            m.line(format!("BUFFER {n}"));
        }
    }

    fn air_step(&mut self) {
        let now = self.now;
        for i in 0..self.modems.len() {
            let MState::Calling { source, target, next_try, give_up } = &mut self.modems[i].state else { continue };
            if now < *next_try {
                continue;
            }
            let (source, target, give_up) = (source.clone(), target.clone(), *give_up);
            *next_try += SETUP_S;
            let answers = (0..self.modems.len()).find(|&j| {
                let m = &self.modems[j];
                self.hears[i][j] && m.listen && matches!(m.state, MState::Idle) && m.calls.contains(&target)
            });
            if let Some(j) = answers {
                self.sessions += 1;
                self.modems[i].state = MState::Session { peer: j, queue: VecDeque::new(), closing: false };
                self.modems[j].state = MState::Session { peer: i, queue: VecDeque::new(), closing: false };
                self.modems[i].line(format!("CONNECTED {source} {target} NARROW"));
                self.modems[j].line("PENDING");
                self.modems[j].line(format!("CONNECTED {source} {target} NARROW"));
            } else if now >= give_up {
                self.modems[i].state = MState::Idle;
                self.modems[i].line("DISCONNECTED");
            }
        }
        for i in 0..self.modems.len() {
            let MState::Session { peer, queue, closing } = &mut self.modems[i].state else { continue };
            let (peer, closing) = (*peer, *closing);
            let n = queue.len().min(RATE);
            let moved: Vec<u8> = queue.drain(..n).collect();
            let left = queue.len();
            if closing && left == 0 && !moved.is_empty() && self.late_data {
                // The two sockets are not ordered: DISCONNECTED overtakes the last bytes.
                self.end_session(i);
                self.modems[peer].to_host.push(Ev::Data(moved));
            } else if !moved.is_empty() {
                self.modems[peer].to_host.push(Ev::Data(moved));
                self.modems[i].line(format!("BUFFER {left}"));
            } else if closing {
                // Everything we queued has arrived. What the other side still
                // had queued is lost, as with the real modem.
                self.end_session(i);
            }
        }
    }

    // ---- Running ----------------------------------------------------------

    /// Pass everything on until nothing more happens at this instant.
    fn settle(&mut self) {
        loop {
            let mut any = false;
            for i in 0..self.nodes.len() {
                let outs = self.nodes[i].as_mut().map_or_else(Vec::new, Node::take_output);
                for out in outs {
                    any = true;
                    let radio = |m: usize| if m == 0 { i } else { self.uhf(i) };
                    match out {
                        Out::ModemLine(m, line) => self.modem_line(radio(m), &line),
                        Out::ModemData(m, data) => self.modem_data(radio(m), &data),
                        Out::ProgLine(line) => self.lines[i].push(line),
                        Out::ProgData(data) => self.data[i].extend(data),
                        Out::Log(line) => self.log.push(format!("{:8.1} {}: {line}", self.now, self.names[i])),
                    }
                }
            }
            for i in 0..self.modems.len() {
                let (station, m) = self.owner[i];
                for event in std::mem::take(&mut self.modems[i].to_host) {
                    any = true;
                    match (&mut self.nodes[station], event) {
                        (Some(node), Ev::Line(line)) => node.input(self.now, In::ModemLine(m, line)),
                        (Some(node), Ev::Data(data)) => node.input(self.now, In::ModemData(m, data)),
                        (None, Ev::Line(line)) => self.lines[i].push(line),
                        (None, Ev::Data(data)) => self.data[i].extend(data),
                    }
                }
            }
            if !any {
                break;
            }
        }
    }

    fn step(&mut self) {
        self.now += DT;
        for node in self.nodes.iter_mut().flatten() {
            node.tick(self.now);
        }
        self.settle();
        self.air_step();
        self.settle();
    }

    fn run(&mut self, seconds: f64) {
        let end = self.now + seconds;
        while self.now < end {
            self.step();
        }
    }

    /// Run until `done`, or fail with the log after `limit` simulated seconds.
    fn run_until(&mut self, limit: f64, what: &str, done: impl Fn(&World) -> bool) {
        let end = self.now + limit;
        while !done(self) {
            if self.now >= end {
                let lines: Vec<String> =
                    self.names.iter().zip(&self.lines).map(|(n, l)| format!("{n}: {l:?} ")).collect();
                panic!("not within {limit} s: {what}\n{}\nprogram lines:\n{}", self.log.join("\n"), lines.join("\n"));
            }
            self.step();
        }
    }

    /// A command from the program at a node, or at a plain station.
    fn prog(&mut self, i: usize, line: &str) {
        match &mut self.nodes[i] {
            Some(node) => node.input(self.now, In::ProgLine(line.to_string())),
            None => self.modem_line(i, line),
        }
        self.settle();
    }

    /// A command that must be answered `OK`.
    fn command(&mut self, i: usize, line: &str) {
        let before = self.lines[i].len();
        self.prog(i, line);
        assert_eq!(self.lines[i].get(before).map(String::as_str), Some("OK"), "{}: {line}", self.names[i]);
    }

    fn send(&mut self, i: usize, bytes: &[u8]) {
        match &mut self.nodes[i] {
            Some(node) => node.input(self.now, In::ProgData(bytes.to_vec())),
            None => self.modem_data(i, bytes),
        }
        self.settle();
    }

    fn count(&self, i: usize, line: &str) -> usize {
        self.lines[i].iter().filter(|l| *l == line).count()
    }

    fn has(&self, i: usize, line: &str) -> bool {
        self.count(i, line) > 0
    }

    fn circuits(&self) -> usize {
        self.nodes.iter().flatten().map(Node::circuits).sum()
    }

    /// The program at `i` registers its call sign and listens.
    fn program(&mut self, i: usize, call: &str) {
        self.command(i, &format!("MYCALL {call}"));
        self.command(i, "LISTEN ON");
    }
}

/// All 256 byte values, then pseudo-random bytes.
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

const CALLS: [&str; 4] = ["LA1AA-7", "LA2BB-7", "LA3CC-7", "LA4DD-7"];

/// A chain of `n` nodes with the program LA1AA at the first and LA9ZZ at the last.
fn chain(n: usize, timers: Timers) -> World {
    let link = CALLS[..n].join(" - ");
    let mut w = World::new(&[&link], &[("LA1AA", CALLS[0]), ("LA9ZZ", CALLS[n - 1])], timers);
    w.program(0, "LA1AA");
    w.program(n - 1, "LA9ZZ");
    w
}

/// LA1AA calls LA9ZZ through the net, and both programs see the session.
fn connect(w: &mut World, last: usize) {
    w.command(0, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run_until(300.0, "both programs connected", |w| {
        w.has(0, "CONNECTED LA1AA LA9ZZ NARROW") && w.has(last, "CONNECTED LA1AA LA9ZZ NARROW")
    });
    let called = &w.lines[last];
    let pending = called.iter().position(|l| l == "PENDING").expect("PENDING at the called program");
    assert_eq!(called[pending + 1], "CONNECTED LA1AA LA9ZZ NARROW");
    assert!(!w.has(0, "PENDING"), "PENDING is for the called side only");
}

fn transfer_in_turns(n: usize, late_data: bool) -> usize {
    let mut w = chain(n, timers());
    w.late_data = late_data;
    turns(&mut w, n).0
}

/// Four blocks each way in turns between the ends of a chain of `n` nodes.
/// Returns the sessions it took and the seconds, setup not counted.
fn turns(w: &mut World, n: usize) -> (usize, f64) {
    let last = n - 1;
    connect(w, last);
    let setup_s = w.now;

    let (mut sent_a, mut sent_z) = (Vec::new(), Vec::new());
    for turn in 0..4 {
        let block = payload(5000, turn);
        w.send(0, &block);
        sent_a.extend_from_slice(&block);
        assert_eq!(w.lines[0].last().map(String::as_str), Some("BUFFER 5000"), "a report follows every write");
        w.run_until(900.0, "data reached LA9ZZ", |w| w.data[last].len() == sent_a.len());
        w.run_until(60.0, "BUFFER 0 at LA1AA", |w| {
            w.lines[0].iter().rev().find(|l| l.starts_with("BUFFER")).unwrap() == "BUFFER 0"
        });

        let block = payload(5000, 100 + turn);
        w.send(last, &block);
        sent_z.extend_from_slice(&block);
        w.run_until(900.0, "data reached LA1AA", |w| w.data[0].len() == sent_z.len());
    }
    assert_eq!(w.data[last], sent_a);
    assert_eq!(w.data[0], sent_z);
    let transfer_s = w.now - setup_s;

    w.command(0, "DISCONNECT");
    w.run_until(300.0, "both programs disconnected", |w| w.has(0, "DISCONNECTED") && w.has(last, "DISCONNECTED"));
    w.run_until(120.0, "no node holds the circuit any more", |w| w.circuits() == 0);
    assert_eq!((w.count(0, "DISCONNECTED"), w.count(last, "DISCONNECTED")), (1, 1));
    assert_eq!(w.data[last], sent_a, "nothing arrives after the close");
    println!(
        "{n} nodes: connected after {setup_s:.0} s, 2 x 20 kB in 8 turns took {transfer_s:.0} s, {} sessions",
        w.sessions
    );
    (w.sessions, transfer_s)
}

#[test]
fn two_nodes() {
    transfer_in_turns(2, false);
}

#[test]
fn three_nodes() {
    transfer_in_turns(3, false);
}

#[test]
fn four_nodes() {
    transfer_in_turns(4, false);
}

/// The modem's command and data sockets are not ordered against each other, so
/// the last frames of a session can arrive after its DISCONNECTED line. They
/// still count: no acknowledgement is lost, so nothing is sent twice and no
/// extra session is needed.
#[test]
fn frames_that_arrive_after_the_session_ended() {
    assert_eq!(transfer_in_turns(3, true), transfer_in_turns(3, false));
}

/// A relay never holds two sessions, and one hop keeps its session while the
/// circuit is in use.
#[test]
fn one_hop_keeps_its_session() {
    let mut w = chain(2, timers());
    connect(&mut w, 1);
    for turn in 0..3 {
        w.send(0, &payload(500, turn));
        w.run_until(60.0, "data reached LA9ZZ", |w| w.data[1].len() == 500 * (turn as usize + 1));
        w.send(1, &payload(500, turn));
        w.run_until(60.0, "data reached LA1AA", |w| w.data[0].len() == 500 * (turn as usize + 1));
    }
    assert_eq!(w.sessions, 1, "one hop needs one session for the whole exchange");
    // Left alone, the session ends; the circuit stays, and data starts a new one.
    w.run(40.0);
    assert!(w.modems.iter().all(|m| matches!(m.state, MState::Idle)), "the session ends when nothing moves");
    w.send(1, b"more");
    w.run_until(60.0, "data after a pause", |w| w.data[0].ends_with(b"more"));
    assert_eq!(w.sessions, 2);
}

#[test]
fn sessions_cut_in_the_middle_of_a_transfer() {
    let mut w = chain(3, timers());
    connect(&mut w, 2);
    let (a, z) = (payload(20_000, 1), payload(12_000, 2));
    w.send(0, &a);
    w.send(2, &z);
    // Drop whatever session the relay is in, again and again, while both
    // directions are under way.
    let mut cuts = 0;
    while w.data[2].len() < a.len() || w.data[0].len() < z.len() {
        w.run(7.3);
        if cuts < 12 && w.drop_session(1) {
            cuts += 1;
        }
        assert!(w.now < 3000.0, "transfer did not finish\n{}", w.log.join("\n"));
    }
    assert!(cuts >= 8, "only {cuts} sessions were cut");
    w.run(60.0);
    assert_eq!(w.data[2], a, "no loss, no repeats, in order");
    assert_eq!(w.data[0], z);
    w.command(2, "DISCONNECT");
    w.run_until(300.0, "both programs disconnected", |w| w.has(0, "DISCONNECTED") && w.has(2, "DISCONNECTED"));
    w.run_until(120.0, "circuit gone", |w| w.circuits() == 0);
}

#[test]
fn disconnect_right_after_a_write_delivers_everything() {
    let mut w = chain(3, timers());
    connect(&mut w, 2);
    let block = payload(3000, 9);
    w.send(0, &block);
    w.command(0, "DISCONNECT");
    w.run_until(600.0, "both programs disconnected", |w| w.has(0, "DISCONNECTED") && w.has(2, "DISCONNECTED"));
    assert_eq!(w.data[2], block);
}

#[test]
fn refused_when_the_program_is_not_listening() {
    let mut w = chain(3, timers());
    w.command(2, "LISTEN OFF");
    w.command(0, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run_until(300.0, "the caller is told", |w| w.has(0, "DISCONNECTED"));
    assert!(!w.lines[0].iter().any(|l| l.starts_with("CONNECTED")));
    assert!(!w.lines[2].iter().any(|l| l.starts_with("CONNECTED") || l == "PENDING"));
    w.run_until(120.0, "circuit gone", |w| w.circuits() == 0);
    // The caller can try again, and it works once the program listens.
    w.command(2, "LISTEN ON");
    connect(&mut w, 2);
}

#[test]
fn refused_when_the_called_program_is_busy() {
    // Two callers, one called station: the second circuit is refused.
    let mut w = World::new(
        &["LA1AA-7 - LA2BB-7 - LA3CC-7", "LA2BB-7 - LA4DD-7"],
        &[("LA1AA", "LA1AA-7"), ("LA9ZZ", "LA3CC-7"), ("LA4DD", "LA4DD-7")],
        timers(),
    );
    let (a, z, d) = (w.index("LA1AA-7"), w.index("LA3CC-7"), w.index("LA4DD-7"));
    w.program(a, "LA1AA");
    w.program(z, "LA9ZZ");
    w.program(d, "LA4DD");
    connect(&mut w, z);
    w.command(d, &format!("CONNECT LA4DD LA9ZZ VIA {NET}"));
    w.run_until(300.0, "the second caller is refused", |w| w.has(d, "DISCONNECTED"));
    assert!(!w.lines[d].iter().any(|l| l.starts_with("CONNECTED")));
    // The first session is not disturbed.
    w.send(a, b"still here");
    w.run_until(300.0, "data on the first circuit", |w| w.data[z] == b"still here");
}

#[test]
fn no_route() {
    let mut w = chain(3, timers());
    // Not a station of the net.
    w.command(0, &format!("CONNECT LA1AA LA8XX VIA {NET}"));
    assert_eq!(w.lines[0].last().map(String::as_str), Some("DISCONNECTED"));
    assert_eq!(w.circuits(), 0);
    // A second CONNECT while one is under way.
    w.command(0, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.prog(0, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    assert_eq!(w.lines[0].last().map(String::as_str), Some("WRONG"));
}

#[test]
fn a_relay_that_cannot_go_on_says_so() {
    let mut w = chain(3, timers());
    // The map says the relay hears the last node; in fact it does not.
    w.hears[1][2] = false;
    w.hears[2][1] = false;
    w.command(0, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run_until(200.0, "the caller is told", |w| w.has(0, "DISCONNECTED"));
    assert!(!w.lines[0].iter().any(|l| l.starts_with("CONNECTED")));
    assert!(w.now < Timers::default().setup_s, "the relay's answer came before the caller's own timeout");
    w.run_until(60.0, "circuit gone", |w| w.circuits() == 0);
}

#[test]
fn nobody_answers_at_all() {
    let mut w = chain(2, Timers { setup_s: 60.0, ..timers() });
    w.cut(0, 1);
    w.command(0, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run_until(200.0, "the caller is told", |w| w.has(0, "DISCONNECTED"));
    assert!(w.now >= 50.0);
    // The neighbour never heard of the circuit, so there is nobody to tell and
    // no reason to keep calling it.
    assert_eq!(w.circuits(), 0);
    // The call that was under way ends; no new one starts.
    w.run(20.0);
    let calls = w.log.len();
    w.run(120.0);
    assert_eq!(
        w.log.len(),
        calls,
        "the node went on calling:
{}",
        w.log.join(
            "
"
        )
    );
}

/// A long transfer in one direction is not "idle" at the sender, though it
/// queues nothing new after the start: its queue is draining.
#[test]
fn a_long_one_way_transfer_outlives_the_idle_timer() {
    let mut w = chain(2, Timers { idle_s: 40.0, ..timers() });
    connect(&mut w, 1);
    let block = payload(60_000, 11);
    w.send(0, &block);
    w.run_until(1500.0, "all of it arrived", |w| w.data[1].len() == block.len() || w.has(0, "DISCONNECTED"));
    assert!(w.data[1] == block, "only {} of {} bytes arrived", w.data[1].len(), block.len());
    assert!(!w.has(0, "DISCONNECTED") && !w.has(1, "DISCONNECTED"));
}

#[test]
fn the_last_bytes_of_a_direct_session_arrive_after_its_end() {
    let mut w = chain(2, timers());
    let p = w.add_plain("LA7PP", &[0]);
    w.late_data = true;
    w.prog(p, "CONNECT LA7PP LA1AA");
    w.run_until(30.0, "incoming direct session", |w| w.has(0, "CONNECTED LA7PP LA1AA NARROW"));
    w.send(p, b"the last block");
    w.prog(p, "DISCONNECT");
    w.run_until(30.0, "session down", |w| w.has(0, "DISCONNECTED"));
    w.run(1.0);
    assert_eq!(w.data[0], b"the last block");
}

#[test]
fn a_hop_lost_for_good_ends_the_session_at_both_ends() {
    let t = Timers { stall_s: 90.0, idle_s: 240.0, ..timers() };
    let mut w = chain(3, t);
    connect(&mut w, 2);
    w.cut(1, 2);
    w.send(0, &payload(2000, 3));
    // The relay cannot pass the data on: it gives up and tells the caller.
    w.run_until(400.0, "the caller is told", |w| w.has(0, "DISCONNECTED"));
    // The called side hears nothing at all and ends the session by itself.
    w.run_until(400.0, "the called program is told", |w| w.has(2, "DISCONNECTED"));
    w.run_until(400.0, "circuit gone", |w| w.circuits() == 0);
    assert!(w.data[2].is_empty());
}

#[test]
fn abort_ends_the_session_at_both_ends() {
    let mut w = chain(3, timers());
    connect(&mut w, 2);
    w.send(0, &payload(4000, 5));
    w.run(5.0);
    w.command(0, "ABORT");
    assert_eq!(w.lines[0].last().map(String::as_str), Some("DISCONNECTED"), "ABORT answers at once");
    w.run_until(300.0, "the called program is told", |w| w.has(2, "DISCONNECTED"));
    w.run_until(120.0, "circuit gone", |w| w.circuits() == 0);
    assert_eq!(w.count(0, "DISCONNECTED"), 1);
}

#[test]
fn two_circuits_through_one_relay() {
    let mut w = World::new(
        &["LA1AA-7 - LA5RR-7 - LA2BB-7", "LA3CC-7 - LA5RR-7 - LA4DD-7"],
        &[("LA1AA", "LA1AA-7"), ("LA2BB", "LA2BB-7"), ("LA3CC", "LA3CC-7"), ("LA4DD", "LA4DD-7")],
        timers(),
    );
    let i = |w: &World, call: &str| w.index(&format!("{call}-7"));
    let (a, b, c, d) = (i(&w, "LA1AA"), i(&w, "LA2BB"), i(&w, "LA3CC"), i(&w, "LA4DD"));
    for (station, call) in [(a, "LA1AA"), (b, "LA2BB"), (c, "LA3CC"), (d, "LA4DD")] {
        w.program(station, call);
    }
    // No VIA: both targets are stations of the net, so they are routed.
    w.command(a, "CONNECT LA1AA LA2BB");
    w.command(c, "CONNECT LA3CC LA4DD");
    w.run_until(600.0, "both circuits connected", |w| {
        w.has(b, "CONNECTED LA1AA LA2BB NARROW") && w.has(d, "CONNECTED LA3CC LA4DD NARROW")
    });
    w.run_until(600.0, "both callers connected", |w| {
        w.has(a, "CONNECTED LA1AA LA2BB NARROW") && w.has(c, "CONNECTED LA3CC LA4DD NARROW")
    });
    let blocks: Vec<Vec<u8>> = (0..4).map(|k| payload(6000, 40 + k)).collect();
    for (station, block) in [a, b, c, d].into_iter().zip(&blocks) {
        w.send(station, block);
    }
    w.run_until(2000.0, "all four directions delivered", |w| {
        [(b, 0), (a, 1), (d, 2), (c, 3)].iter().all(|&(station, k)| w.data[station].len() == blocks[k].len())
    });
    assert_eq!(w.data[b], blocks[0]);
    assert_eq!(w.data[a], blocks[1]);
    assert_eq!(w.data[d], blocks[2]);
    assert_eq!(w.data[c], blocks[3]);
    w.command(a, "DISCONNECT");
    w.command(d, "DISCONNECT");
    w.run_until(600.0, "all disconnected", |w| [a, b, c, d].iter().all(|&s| w.count(s, "DISCONNECTED") == 1));
    w.run_until(120.0, "circuits gone", |w| w.circuits() == 0);
}

#[test]
fn another_path_when_the_first_neighbour_does_not_answer() {
    // Two equally short ways from LA1AA-7 to LA4DD-7; LA2BB-7 is named first.
    let mut w = World::new(
        &["LA1AA-7 - LA2BB-7 - LA4DD-7", "LA1AA-7 - LA3CC-7 - LA4DD-7"],
        &[("LA1AA", "LA1AA-7"), ("LA9ZZ", "LA4DD-7")],
        Timers { setup_s: 300.0, ..timers() },
    );
    let (a, b, c, d) = (w.index("LA1AA-7"), w.index("LA2BB-7"), w.index("LA3CC-7"), w.index("LA4DD-7"));
    w.program(a, "LA1AA");
    w.program(d, "LA9ZZ");
    // LA2BB-7 is switched off.
    w.cut(a, b);
    w.cut(b, d);
    w.command(a, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run_until(300.0, "connected the other way", |w| {
        w.has(a, "CONNECTED LA1AA LA9ZZ NARROW") && w.has(d, "CONNECTED LA1AA LA9ZZ NARROW")
    });
    assert!(w.log.iter().any(|l| l.contains("trying LA3CC-7")), "{}", w.log.join("\n"));
    w.send(d, b"hello");
    w.run_until(300.0, "data back", |w| w.data[a] == b"hello");
    let _ = c;
}

#[test]
fn direct_calls_pass_through() {
    let mut w = chain(2, timers());
    // A station outside the net that hears the first node.
    let p = w.add_plain("LA7PP", &[0]);

    // Out: the target is in no net, so the call goes to the modem as it is.
    w.command(0, "CONNECT LA1AA LA7PP");
    w.run_until(30.0, "direct session up", |w| w.has(0, "CONNECTED LA1AA LA7PP NARROW"));
    assert!(w.has(p, "CONNECTED LA1AA LA7PP NARROW"));
    assert_eq!(w.circuits(), 0, "no circuit for a direct call");
    let (out, back) = (payload(700, 1), payload(900, 2));
    w.send(0, &out);
    assert_eq!(w.lines[0].last().map(String::as_str), Some("BUFFER 700"), "the modem's BUFFER lines pass through");
    w.send(p, &back);
    w.run_until(60.0, "data both ways", |w| w.data[p] == out && w.data[0] == back);
    w.command(0, "DISCONNECT");
    w.run_until(30.0, "direct session down", |w| w.has(0, "DISCONNECTED") && w.has(p, "DISCONNECTED"));
    assert_eq!(w.count(0, "DISCONNECTED"), 1);

    // In: the plain station calls the program's call sign.
    w.lines[0].clear();
    w.data[0].clear();
    w.prog(p, "CONNECT LA7PP LA1AA");
    w.run_until(30.0, "incoming direct session", |w| w.has(0, "CONNECTED LA7PP LA1AA NARROW"));
    assert_eq!(w.lines[0].iter().filter(|l| *l == "PENDING").count(), 1);
    w.send(p, b"hello");
    w.run_until(30.0, "data in", |w| w.data[0] == b"hello");
    w.prog(p, "DISCONNECT");
    w.run_until(30.0, "incoming session down", |w| w.has(0, "DISCONNECTED"));

    // The net still works afterwards.
    w.lines[0].clear();
    connect(&mut w, 1);
}

#[test]
fn a_call_nobody_can_take_is_dropped() {
    let mut w = chain(2, timers());
    let p = w.add_plain("LA7PP", &[0]);
    w.command(0, "LISTEN OFF");
    let before = w.lines[0].len();
    w.prog(p, "CONNECT LA7PP LA1AA");
    w.run_until(30.0, "the caller is dropped", |w| w.has(p, "DISCONNECTED"));
    assert_eq!(w.lines[0].len(), before, "the program hears nothing of it");
    // Calling the node's own call sign without speaking its protocol ends too.
    w.lines[p].clear();
    w.prog(p, "CONNECT LA7PP LA1AA-7");
    w.run_until(10.0, "session with the node", |w| w.has(p, "CONNECTED LA7PP LA1AA-7 NARROW"));
    w.send(p, b"[WL2K-5.0-B2FWIHJM$]\r");
    w.run_until(30.0, "the node hangs up", |w| w.has(p, "DISCONNECTED"));
}

#[test]
fn the_program_goes_away_in_the_middle() {
    let mut w = chain(3, timers());
    connect(&mut w, 2);
    w.nodes[0].as_mut().unwrap().input(w.now, In::ProgClosed);
    w.settle();
    w.run_until(300.0, "the called program is told", |w| w.has(2, "DISCONNECTED"));
    w.run_until(120.0, "circuit gone", |w| w.circuits() == 0);
}

#[test]
fn the_modem_connection_comes_back() {
    let mut w = chain(2, timers());
    connect(&mut w, 1);
    // The first node loses its modem: the radio session is gone with it.
    w.drop_session(0);
    w.nodes[0].as_mut().unwrap().input(w.now, In::ModemDown(0));
    w.settle();
    w.run(5.0);
    w.nodes[0].as_mut().unwrap().input(w.now, In::ModemUp(0));
    w.settle();
    assert_eq!(w.modems[0].calls, ["LA1AA-7", "LA1AA"], "the call signs are set again");
    w.send(0, b"after the break");
    w.run_until(120.0, "data after the modem came back", |w| w.data[1] == b"after the break");
}

// ---- Several modems per node --------------------------------------------------

/// The chain LA1AA-7 - LA2BB-7 - LA3CC-7, where the relay reaches LA3CC-7 on its
/// second radio. LA1AA is at the first node and LA9ZZ at the last.
fn chain_with_two_radio_relay(timers: Timers) -> World {
    let link = CALLS[..3].join(" - ");
    let stations = [("LA1AA", CALLS[0]), ("LA9ZZ", CALLS[2])];
    let mut w = World::two_radios(&[&link], &stations, &[(CALLS[1], &[CALLS[2]])], timers);
    w.program(0, "LA1AA");
    w.program(2, "LA9ZZ");
    w
}

/// A relay with a radio for each side keeps both sessions: the whole exchange
/// takes two, where a relay with one radio changes sides again and again.
#[test]
fn a_relay_with_two_radios_keeps_both_sessions() {
    let (one_radio, one_radio_s) = turns(&mut chain(3, timers()), 3);
    let mut w = chain_with_two_radio_relay(timers());
    let uhf = w.uhf(1);
    assert_eq!(w.modems[1].calls, ["LA2BB-7"]);
    assert_eq!(w.modems[uhf].calls, ["LA2BB-7"]);
    let (sessions, s) = turns(&mut w, 3);
    assert_eq!(sessions, 2, "one session per hop for the whole exchange\n{}", w.log.join("\n"));
    assert!(one_radio > 2 * sessions, "one radio took {one_radio} sessions");
    assert!(s < one_radio_s, "{s:.0} s with two radios, {one_radio_s:.0} s with one");
    let relay = |text: &str| w.log.iter().any(|l| l.contains(&format!("LA2BB-7: {text}")));
    assert!(relay("[vhf] link session with LA1AA-7") && relay("[uhf] link session with LA3CC-7"));
    assert!(!relay("[vhf] link session with LA3CC-7") && !relay("[uhf] link session with LA1AA-7"));
}

/// Both of the relay's radios are in a session at the same time.
#[test]
fn both_radios_of_a_relay_work_at_once() {
    let mut w = chain_with_two_radio_relay(timers());
    let uhf = w.uhf(1);
    connect(&mut w, 2);
    let (a, z) = (payload(20_000, 1), payload(20_000, 2));
    w.send(0, &a);
    w.send(2, &z);
    let (mut both, mut steps) = (0, 0);
    while w.data[2].len() < a.len() || w.data[0].len() < z.len() {
        w.step();
        steps += 1;
        let busy = |i: usize| matches!(w.modems[i].state, MState::Session { .. });
        both += usize::from(busy(1) && busy(uhf));
        assert!(w.now < 1000.0, "transfer did not finish\n{}", w.log.join("\n"));
    }
    assert!(both * 10 > steps * 9, "both radios were busy in only {both} of {steps} steps");
    assert_eq!((&w.data[2], &w.data[0]), (&a, &z));
    assert_eq!(w.sessions, 2);
}

/// One modem is lost: the other radio goes on, and the lost one takes up its
/// neighbours again when it is back.
#[test]
fn one_of_two_modems_goes_away() {
    let mut w = chain_with_two_radio_relay(timers());
    let uhf = w.uhf(1);
    connect(&mut w, 2);
    w.drop_session(uhf);
    w.nodes[1].as_mut().unwrap().input(w.now, In::ModemDown(1));
    w.modems[uhf].calls.clear();
    w.settle();
    // The relay still takes over what LA1AA sends.
    let block = payload(3000, 4);
    w.send(0, &block);
    w.run_until(120.0, "the relay holds the block", |w| {
        w.lines[0].iter().rev().find(|l| l.starts_with("BUFFER")).unwrap() == "BUFFER 0"
    });
    assert!(w.data[2].is_empty());
    assert!(matches!(w.modems[uhf].state, MState::Idle), "nothing is sent to a modem that is not there");
    w.nodes[1].as_mut().unwrap().input(w.now, In::ModemUp(1));
    w.settle();
    assert_eq!(w.modems[uhf].calls, ["LA2BB-7"], "the call sign is set again");
    w.run_until(120.0, "the block arrives", |w| w.data[2] == block);
    assert!(!w.has(0, "DISCONNECTED") && !w.has(2, "DISCONNECTED"));
}

/// Direct calls have their own modem. It alone answers to the program's call
/// signs, and a direct session on it does not stop the other radio's relaying.
#[test]
fn direct_calls_on_their_own_radio() {
    let link = CALLS[..3].join(" - ");
    let stations = [("LA1AA", CALLS[0]), ("LA9ZZ", CALLS[2])];
    let spec = NetSpec { name: NET, links: &[&link], stations: &stations, second: &[] };
    let mut w = World::build(&[spec], &[CALLS[1]], timers());
    let uhf = w.uhf(1);
    w.program(0, "LA1AA");
    w.program(2, "LA9ZZ");
    w.program(1, "LA2BB");
    assert_eq!(w.modems[1].calls, ["LA2BB-7"], "the net's radio listens for the node only");
    assert_eq!(w.modems[uhf].calls, ["LA2BB-7", "LA2BB"]);
    let on_uhf = w.add_plain("LA7PP", &[uhf]);
    let on_vhf = w.add_plain("LA8QQ", &[1]);

    // Out, on the second radio.
    w.command(1, "CONNECT LA2BB LA7PP");
    w.run_until(30.0, "direct session up", |w| w.has(1, "CONNECTED LA2BB LA7PP NARROW"));
    assert!(w.has(on_uhf, "CONNECTED LA2BB LA7PP NARROW"));
    assert!(matches!(w.modems[1].state, MState::Idle));

    // Meanwhile the first radio relays a circuit.
    connect(&mut w, 2);
    let block = payload(4000, 6);
    w.send(0, &block);
    w.send(1, b"to the direct station");
    w.run_until(600.0, "relayed during the direct session", |w| w.data[2] == block);
    w.run_until(60.0, "direct data", |w| w.data[on_uhf] == b"to the direct station");
    assert!(!w.has(1, "DISCONNECTED"), "the direct session is still up");

    // Only the direct radio's own lines reach the program.
    for (m, line) in [(0, "PTT ON"), (1, "PTT OFF"), (0, "IAMALIVE"), (1, "BUSY ON")] {
        w.nodes[1].as_mut().unwrap().input(w.now, In::ModemLine(m, line.to_string()));
    }
    w.settle();
    assert!(w.has(1, "PTT OFF") && w.has(1, "BUSY ON"));
    assert!(!w.has(1, "PTT ON") && !w.has(1, "IAMALIVE"));

    w.command(1, "DISCONNECT");
    w.run_until(30.0, "direct session down", |w| w.has(1, "DISCONNECTED") && w.has(on_uhf, "DISCONNECTED"));

    // In: the program's call sign answers on the direct radio, not on the other.
    w.lines[1].clear();
    w.prog(on_vhf, "CONNECT LA8QQ LA2BB");
    w.prog(on_uhf, "CONNECT LA7PP LA2BB");
    w.run_until(30.0, "incoming direct session", |w| w.has(1, "CONNECTED LA7PP LA2BB NARROW"));
    w.run_until(30.0, "no answer on the net's radio", |w| w.has(on_vhf, "DISCONNECTED"));
    assert!(!w.lines[on_vhf].iter().any(|l| l.starts_with("CONNECTED")));
    assert_eq!(w.lines[1].iter().filter(|l| l.starts_with("CONNECTED")).count(), 1);

    // Modems that come back get the call signs that are theirs.
    w.drop_session(1);
    w.drop_session(uhf);
    for m in [0, 1] {
        w.nodes[1].as_mut().unwrap().input(w.now, In::ModemDown(m));
        w.nodes[1].as_mut().unwrap().input(w.now, In::ModemUp(m));
    }
    w.settle();
    assert_eq!(w.modems[1].calls, ["LA2BB-7"]);
    assert_eq!(w.modems[uhf].calls, ["LA2BB-7", "LA2BB"]);
}

/// Two nets share the hop LA2BB-7 - LA3CC-7, each on its own radio. A circuit
/// stays on its net's radio, and a session lost on one does not touch the other.
#[test]
fn one_neighbour_on_two_radios_in_two_nets() {
    let one = NetSpec {
        name: "NETONE",
        links: &["LA1AA-7 - LA2BB-7 - LA3CC-7"],
        stations: &[("LA1AA", "LA1AA-7"), ("LA3CC", "LA3CC-7")],
        second: &[],
    };
    let two = NetSpec {
        name: "NETTWO",
        links: &["LA4DD-7 - LA2BB-7 - LA3CC-7 - LA5EE-7"],
        stations: &[("LA4DD", "LA4DD-7"), ("LA5EE", "LA5EE-7")],
        second: &[("LA2BB-7", &["LA3CC-7"]), ("LA3CC-7", &["LA2BB-7"])],
    };
    let mut w = World::build(&[one, two], &[], timers());
    let i = |w: &World, call: &str| w.index(&format!("{call}-7"));
    let (a, b, c, d, e) = (i(&w, "LA1AA"), i(&w, "LA2BB"), i(&w, "LA3CC"), i(&w, "LA4DD"), i(&w, "LA5EE"));
    for (station, call) in [(a, "LA1AA"), (c, "LA3CC"), (d, "LA4DD"), (e, "LA5EE")] {
        w.program(station, call);
    }
    w.command(a, "CONNECT LA1AA LA3CC VIA NETONE");
    w.command(d, "CONNECT LA4DD LA5EE VIA NETTWO");
    w.run_until(600.0, "both circuits connected", |w| {
        w.has(a, "CONNECTED LA1AA LA3CC NARROW") && w.has(d, "CONNECTED LA4DD LA5EE NARROW")
    });
    let blocks: Vec<Vec<u8>> = (0..4).map(|k| payload(12_000, 70 + k)).collect();
    for (station, block) in [a, c, d, e].into_iter().zip(&blocks) {
        w.send(station, block);
    }
    // The first radio's session between the two nodes drops again and again.
    let mut cuts = 0;
    let arrived = |w: &World| [(c, 0), (a, 1), (e, 2), (d, 3)].iter().all(|&(s, k)| w.data[s].len() == blocks[k].len());
    while !arrived(&w) {
        w.run(9.1);
        if cuts < 6 && matches!(w.modems[b].state, MState::Session { peer, .. } if peer == c) && w.drop_session(b) {
            cuts += 1;
        }
        assert!(w.now < 4000.0, "transfer did not finish\n{}", w.log.join("\n"));
    }
    assert!(cuts >= 3, "only {cuts} sessions were cut");
    assert_eq!((&w.data[c], &w.data[a]), (&blocks[0], &blocks[1]));
    assert_eq!((&w.data[e], &w.data[d]), (&blocks[2], &blocks[3]));
    let relay = |text: &str| w.log.iter().any(|l| l.contains(&format!("LA2BB-7: {text}")));
    assert!(relay("[vhf] link session with LA3CC-7") && relay("[uhf] link session with LA3CC-7"));
    let dropped = w.log.iter().filter(|l| l.contains("LA2BB-7: [uhf] link session with LA3CC-7")).count();
    assert!(dropped <= 2, "the second radio's session was not cut, yet it started {dropped} times");
    w.command(a, "DISCONNECT");
    w.command(d, "DISCONNECT");
    w.run_until(600.0, "all disconnected", |w| [a, c, d, e].iter().all(|&s| w.count(s, "DISCONNECTED") == 1));
    w.run_until(120.0, "circuits gone", |w| w.circuits() == 0);
}

/// The map says a neighbour is on one radio, and it calls on the other: the
/// circuit is answered where it came in.
#[test]
fn a_circuit_is_answered_on_the_radio_it_came_in_on() {
    let stations = [("LA1AA", CALLS[0]), ("LA9ZZ", CALLS[1])];
    let link = CALLS[..2].join(" - ");
    // LA2BB-7 believes it reaches LA1AA-7 on its second radio.
    let mut w = World::two_radios(&[&link], &stations, &[(CALLS[1], &[CALLS[0]])], timers());
    let uhf = w.uhf(1);
    w.cut(0, uhf);
    w.join(0, 1);
    w.program(0, "LA1AA");
    w.program(1, "LA9ZZ");
    connect(&mut w, 1);
    w.send(0, b"out");
    w.send(1, b"back");
    w.run_until(120.0, "data both ways", |w| w.data[1] == b"out" && w.data[0] == b"back");
    // Also after the session has ended, when the called side has to call.
    w.run(40.0);
    assert!(w.modems.iter().all(|m| matches!(m.state, MState::Idle)));
    w.send(1, b"later");
    w.run_until(120.0, "data after a pause", |w| w.data[0].ends_with(b"later"));
    assert!(!w.log.iter().any(|l| l.contains("[uhf] link session")));
}

/// The next-shortest path may leave on the other radio.
#[test]
fn another_path_on_the_other_radio() {
    let mut w = World::two_radios(
        &["LA1AA-7 - LA2BB-7 - LA4DD-7", "LA1AA-7 - LA3CC-7 - LA4DD-7"],
        &[("LA1AA", "LA1AA-7"), ("LA9ZZ", "LA4DD-7")],
        &[("LA1AA-7", &["LA3CC-7"])],
        Timers { setup_s: 300.0, ..timers() },
    );
    let (a, b, d) = (w.index("LA1AA-7"), w.index("LA2BB-7"), w.index("LA4DD-7"));
    w.program(a, "LA1AA");
    w.program(d, "LA9ZZ");
    // LA2BB-7 is switched off.
    w.cut(a, b);
    w.cut(b, d);
    w.command(a, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run_until(300.0, "connected the other way", |w| {
        w.has(a, "CONNECTED LA1AA LA9ZZ NARROW") && w.has(d, "CONNECTED LA1AA LA9ZZ NARROW")
    });
    assert!(w.log.iter().any(|l| l.contains("LA1AA-7: [uhf] link session with LA3CC-7")), "{}", w.log.join("\n"));
    w.send(d, b"hello");
    w.run_until(300.0, "data back", |w| w.data[a] == b"hello");
}

/// A modem that is not connected is passed by, when there is another way.
#[test]
fn another_path_when_a_modem_is_away() {
    let mut w = World::two_radios(
        &["LA1AA-7 - LA2BB-7 - LA4DD-7", "LA1AA-7 - LA3CC-7 - LA4DD-7"],
        &[("LA1AA", "LA1AA-7"), ("LA9ZZ", "LA4DD-7")],
        &[("LA1AA-7", &["LA3CC-7"])],
        timers(),
    );
    let (a, d) = (w.index("LA1AA-7"), w.index("LA4DD-7"));
    w.program(a, "LA1AA");
    w.program(d, "LA9ZZ");
    // The radio towards LA2BB-7, the first choice, has lost its modem.
    w.nodes[a].as_mut().unwrap().input(w.now, In::ModemDown(0));
    w.command(a, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run(10.0);
    assert!(!w.log.iter().any(|l| l.contains("trying")), "a modem may be away for a moment");
    w.run_until(60.0, "connected the other way", |w| w.has(a, "CONNECTED LA1AA LA9ZZ NARROW"));
    assert!(w.log.iter().any(|l| l.contains("no modem for LA2BB-7, trying LA3CC-7")), "{}", w.log.join("\n"));
}

/// With no other way, the circuit waits for the modem.
#[test]
fn a_circuit_waits_for_the_only_modem_that_leads_on() {
    let mut w = chain_with_two_radio_relay(timers());
    w.nodes[1].as_mut().unwrap().input(w.now, In::ModemDown(1));
    w.command(0, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run(60.0);
    assert!(!w.has(0, "DISCONNECTED") && w.circuits() == 2, "{}", w.log.join("\n"));
    w.nodes[1].as_mut().unwrap().input(w.now, In::ModemUp(1));
    w.settle();
    w.run_until(30.0, "connected when the modem is back", |w| w.has(0, "CONNECTED LA1AA LA9ZZ NARROW"));
}

#[test]
#[should_panic(expected = "names modem 1")]
fn a_modem_that_is_not_there() {
    let topology = Topology::new(&["LA1AA-7 - LA2BB-7".to_string()], &BTreeMap::new()).unwrap();
    let mut net = Net::new(NET, topology);
    net.neighbours.insert("LA2BB-7".to_string(), 1);
    Node::new(NodeConfig::single("LA1AA-7", vec![net], timers()), 1);
}

/// The radio towards a neighbour is away, not the neighbour: a station behind
/// it is still reached, the long way round on the other radio.
#[test]
fn the_called_node_is_reached_on_the_other_radio() {
    let mut w = World::two_radios(
        &["LA1AA-7 - LA2BB-7", "LA1AA-7 - LA3CC-7 - LA2BB-7"],
        &[("LA1AA", "LA1AA-7"), ("LA9ZZ", "LA2BB-7")],
        &[("LA1AA-7", &["LA3CC-7"])],
        timers(),
    );
    let (a, b) = (w.index("LA1AA-7"), w.index("LA2BB-7"));
    w.program(a, "LA1AA");
    w.program(b, "LA9ZZ");
    w.nodes[a].as_mut().unwrap().input(w.now, In::ModemDown(0));
    w.command(a, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run_until(90.0, "connected through LA3CC-7", |w| w.has(b, "CONNECTED LA1AA LA9ZZ NARROW"));
    assert!(w.log.iter().any(|l| l.contains("no modem for LA2BB-7, trying LA3CC-7")), "{}", w.log.join("\n"));
    w.send(b, b"hello");
    w.run_until(120.0, "data back", |w| w.data[a] == b"hello");
}

/// Both modems are away, and the first choice's comes back: the circuit has
/// not been moved to the other one, and nothing was given up on.
#[test]
fn the_first_choice_is_kept_while_no_modem_is_there() {
    let mut w = World::two_radios(
        &["LA1AA-7 - LA2BB-7 - LA4DD-7", "LA1AA-7 - LA3CC-7 - LA4DD-7"],
        &[("LA1AA", "LA1AA-7"), ("LA9ZZ", "LA4DD-7")],
        &[("LA1AA-7", &["LA3CC-7"])],
        timers(),
    );
    let (a, d) = (w.index("LA1AA-7"), w.index("LA4DD-7"));
    w.program(a, "LA1AA");
    w.program(d, "LA9ZZ");
    for m in [0, 1] {
        w.nodes[a].as_mut().unwrap().input(w.now, In::ModemDown(m));
    }
    w.command(a, &format!("CONNECT LA1AA LA9ZZ VIA {NET}"));
    w.run(40.0);
    w.nodes[a].as_mut().unwrap().input(w.now, In::ModemUp(0));
    w.settle();
    w.run_until(40.0, "connected through the first choice", |w| w.has(a, "CONNECTED LA1AA LA9ZZ NARROW"));
    assert!(!w.log.iter().any(|l| l.contains("trying")), "{}", w.log.join("\n"));
    assert!(w.log.iter().any(|l| l.contains("LA1AA-7: [vhf] link session with LA2BB-7")));
}
