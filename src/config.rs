//! The configuration file (`vardenet.toml`) and the net files it names.

use crate::host::{norm, valid_call, valid_net_name};
use crate::node::{Net, NodeConfig, Timers};
use crate::topology::Topology;
use serde::de::value::MapAccessDeserializer;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

pub const DEFAULT_LISTEN: &str = "127.0.0.1:8400";
pub const DEFAULT_MODEM: &str = "127.0.0.1:8300";

/// The name of the modem when the configuration has `modem = "host:port"`.
pub const MODEM_NAME: &str = "modem";

/// One VardeFM modem: one radio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Modem {
    /// What the configuration calls it.
    pub name: String,
    pub host: String,
    pub cmd_port: u16,
    /// One higher than the command port, unless a test harness hands out other ports.
    pub data_port: u16,
}

impl Modem {
    /// A modem on the usual pair of ports: `cmd_port` and the one above.
    pub fn new(name: impl Into<String>, host: impl Into<String>, cmd_port: u16) -> Self {
        Self { name: name.into(), host: host.into(), cmd_port, data_port: cmd_port + 1 }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// This node's call sign on the air.
    pub node: String,
    /// Where the local program connects: host and command port (data is one higher).
    pub listen: (String, u16),
    /// The modems, in the order of the file. The nets and `direct` refer to
    /// them by their place here.
    pub modems: Vec<Modem>,
    /// The modem for direct calls.
    pub direct: usize,
    pub nets: Vec<Net>,
    pub timers: Timers,
}

impl Config {
    pub fn node_config(&self) -> NodeConfig {
        NodeConfig {
            node: self.node.clone(),
            nets: self.nets.clone(),
            modems: self.modems.iter().map(|m| m.name.clone()).collect(),
            direct: self.direct,
            timers: self.timers.clone(),
        }
    }

    /// What `net` uses modem `m` for at this node: its neighbours there.
    pub fn neighbours_on(&self, net: &Net, m: usize) -> Vec<String> {
        let all = net.topology.neighbours(&self.node);
        all.into_iter().filter(|n| net.modem_for(n) == m).map(str::to_string).collect()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    node: String,
    listen: Option<String>,
    modem: Option<RawModems>,
    direct: Option<String>,
    #[serde(default)]
    net: BTreeMap<String, RawNet>,
    #[serde(default)]
    timers: RawTimers,
}

/// `modem = "host:port"`, or one `[modem.NAME]` table per modem, kept in the
/// order of the file.
enum RawModems {
    One(String),
    Named(Vec<(String, RawModem)>),
}

/// A named modem: a table with `address`, or the address alone.
struct RawModem {
    address: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModemTable {
    address: String,
}

impl<'de> Deserialize<'de> for RawModem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawModem;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("address = \"host:port\"")
            }

            fn visit_str<E>(self, v: &str) -> Result<RawModem, E> {
                Ok(RawModem { address: v.to_string() })
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<RawModem, A::Error> {
                let table = RawModemTable::deserialize(MapAccessDeserializer::new(map))?;
                Ok(RawModem { address: table.address })
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for RawModems {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawModems;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("\"host:port\", or a [modem.NAME] table for each modem")
            }

            fn visit_str<E>(self, v: &str) -> Result<RawModems, E> {
                Ok(RawModems::One(v.to_string()))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RawModems, A::Error> {
                let mut named = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    named.push(entry);
                }
                Ok(RawModems::Named(named))
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNet {
    file: Option<PathBuf>,
    links: Option<Vec<String>>,
    stations: Option<BTreeMap<String, String>>,
    /// The modem for this net's neighbours.
    modem: Option<String>,
    /// Neighbour to modem, for the neighbours on another one.
    #[serde(default)]
    neighbours: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNetFile {
    links: Vec<String>,
    #[serde(default)]
    stations: BTreeMap<String, String>,
}

/// Seconds. Each one defaults to the value in [`Timers::default`].
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTimers {
    linger: Option<f64>,
    setup: Option<f64>,
    stall: Option<f64>,
    idle: Option<f64>,
}

/// `host:port`, with the port from 1 to 65534 (the data port is one higher).
fn address(key: &str, value: &str) -> Result<(String, u16), String> {
    let bad = || format!("{key} = {value:?}: write host:port, with the port from 1 to 65534");
    let (host, port) = value.rsplit_once(':').ok_or_else(bad)?;
    let port: u16 = port.parse().map_err(|_| bad())?;
    if host.is_empty() || port == 0 || port == u16::MAX {
        return Err(bad());
    }
    Ok((host.to_string(), port))
}

/// Modem name: 1-16 characters A-Z/a-z/0-9/`_`/`-`.
fn valid_modem_name(n: &str) -> bool {
    (1..=16).contains(&n.len()) && n.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Whether two host names are surely the same machine, as far as the text tells.
fn same_host(a: &str, b: &str) -> bool {
    let local = |h: &str| match h.to_lowercase().as_str() {
        "localhost" | "::1" | "[::1]" => "127.0.0.1".to_string(),
        h => h.to_string(),
    };
    local(a) == local(b)
}

/// Whether a server listening on `listen` takes the port on `host` too: the
/// same host, or every address of this machine and `host` is this machine.
fn listens_on(listen: &str, host: &str) -> bool {
    let every = matches!(listen, "0.0.0.0" | "::" | "[::]");
    same_host(listen, host) || (every && (same_host(host, "127.0.0.1") || same_host(host, listen)))
}

/// The modems, in the order of the file. None may be on the ports where the
/// program connects (`listen`), or on another modem's.
fn modems(raw: Option<RawModems>, listen: &(String, u16)) -> Result<Vec<Modem>, String> {
    let listed = match raw {
        None => vec![(MODEM_NAME.to_string(), "modem".to_string(), DEFAULT_MODEM.to_string())],
        Some(RawModems::One(addr)) => vec![(MODEM_NAME.to_string(), "modem".to_string(), addr)],
        Some(RawModems::Named(named)) => {
            named.into_iter().map(|(name, m)| (name.clone(), format!("modem.{name}.address"), m.address)).collect()
        }
    };
    if listed.is_empty() {
        return Err("modem: give \"host:port\", or a [modem.NAME] table for each modem".to_string());
    }
    let mut modems: Vec<Modem> = Vec::new();
    for (name, key, addr) in listed {
        if !valid_modem_name(&name) {
            return Err(format!("modem.{name}: a modem name is 1 to 16 characters from A-Z, a-z, 0-9, _ and -"));
        }
        let (host, port) = address(&key, &addr)?;
        let modem = Modem::new(name, host, port);
        let overlap = |port: u16| [port, port + 1].iter().any(|p| [modem.cmd_port, modem.data_port].contains(p));
        let clash = |host: &str, port: u16| same_host(host, &modem.host) && overlap(port);
        if listens_on(&listen.0, &modem.host) && overlap(listen.1) {
            return Err(format!("{key} = {addr:?}: the program connects on these ports (see listen)"));
        }
        // Two modems on one port would both be the same radio.
        if let Some(other) = modems.iter().find(|o| clash(&o.host, o.cmd_port)) {
            return Err(format!(
                "{key} = {addr:?}: modem {} is on these ports (each modem takes its port and the one above)",
                other.name
            ));
        }
        modems.push(modem);
    }
    Ok(modems)
}

fn seconds(key: &str, value: Option<f64>, default: f64) -> Result<f64, String> {
    match value {
        None => Ok(default),
        Some(v) if v.is_finite() && (1.0..=86_400.0).contains(&v) => Ok(v),
        Some(v) => Err(format!("timers.{key} = {v}: must be from 1 to 86400 seconds")),
    }
}

/// Read and check a configuration file. The error says which file, key and why.
pub fn load(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&text, path.parent().unwrap_or(Path::new("."))).map_err(|e| format!("{}: {e}", path.display()))
}

/// `dir`: where net files named in the text are looked for.
pub fn parse(text: &str, dir: &Path) -> Result<Config, String> {
    let raw: RawConfig = toml::from_str(text).map_err(|e| e.to_string())?;
    let node = norm(&raw.node);
    if !valid_call(&node) {
        return Err(format!("node = {:?}: not a valid call sign", raw.node));
    }
    let defaults = Timers::default();
    let timers = Timers {
        linger_s: seconds("linger", raw.timers.linger, defaults.linger_s)?,
        setup_s: seconds("setup", raw.timers.setup, defaults.setup_s)?,
        stall_s: seconds("stall", raw.timers.stall, defaults.stall_s)?,
        idle_s: seconds("idle", raw.timers.idle, defaults.idle_s)?,
        ..defaults
    };
    let listen = address("listen", raw.listen.as_deref().unwrap_or(DEFAULT_LISTEN))?;
    let modems = modems(raw.modem, &listen)?;
    let modem = |key: &str, name: &str| {
        modems.iter().position(|m| m.name == name).ok_or_else(|| {
            let names: Vec<&str> = modems.iter().map(|m| m.name.as_str()).collect();
            format!("{key} = {name:?}: no such modem (there is {})", names.join(", "))
        })
    };
    let direct = raw.direct.as_deref().map_or(Ok(0), |name| modem("direct", name))?;
    let mut nets: Vec<Net> = Vec::new();
    for (name, net) in raw.net {
        let key = format!("net.{name}");
        if !valid_net_name(&name) {
            return Err(format!("{key}: a net name is 3 to 9 characters from A-Z, 0-9, _ and -"));
        }
        let on = net.modem.as_deref().map_or(Ok(0), |m| modem(&format!("{key}.modem"), m))?;
        let (links, stations) = match net {
            RawNet { file: Some(file), links: None, stations: None, .. } => {
                let file = dir.join(file);
                let text = std::fs::read_to_string(&file).map_err(|e| format!("{key}: {}: {e}", file.display()))?;
                let raw: RawNetFile = toml::from_str(&text).map_err(|e| format!("{key}: {}: {e}", file.display()))?;
                (raw.links, raw.stations)
            }
            RawNet { file: None, links: Some(links), stations, .. } => (links, stations.unwrap_or_default()),
            RawNet { file: Some(_), .. } => return Err(format!("{key}: give either file or links and stations")),
            RawNet { file: None, links: None, .. } => return Err(format!("{key}: needs file or links")),
        };
        let topology = Topology::new(&links, &stations).map_err(|e| format!("{key}: {e}"))?;
        if !topology.has_node(&node) {
            return Err(format!("{key}: this node ({node}) is not in its links"));
        }
        if nets.iter().any(|n| n.name == norm(&name)) {
            return Err(format!("{key}: the net is defined twice (names differ only in case)"));
        }
        let mut neighbours = BTreeMap::new();
        for (call, m) in &net.neighbours {
            let key = format!("{key}.neighbours.{call}");
            let neighbour = norm(call);
            if !topology.neighbours(&node).contains(&neighbour.as_str()) {
                return Err(format!("{key}: not a neighbour of this node ({node}) in the net's links"));
            }
            if neighbours.insert(neighbour, modem(&key, m)?).is_some() {
                return Err(format!("{key}: the neighbour is given twice (call signs differ only in case)"));
            }
        }
        nets.push(Net { name: norm(&name), topology, modem: on, neighbours });
    }
    if nets.is_empty() {
        return Err("no net: add a [net.NAME] table".to_string());
    }
    Ok(Config { node, listen, modems, direct, nets, timers })
}

#[cfg(test)]
mod tests {
    use super::*;

    const INLINE: &str = r#"
node = "la2t-7"

[net.LA2TNET]
links = ["LA1AAA-7 - LA2T-7 - LA3DDD-7", "LA2T-7 - LA5XYZ-7"]

[net.LA2TNET.stations]
"LA1AAA" = "LA1AAA-7"
"LA2T-10" = "LA3DDD-7"
"#;

    fn err(text: &str) -> String {
        parse(text, Path::new(".")).unwrap_err()
    }

    #[test]
    fn inline_net_and_defaults() {
        let c = parse(INLINE, Path::new(".")).unwrap();
        assert_eq!(c.node, "LA2T-7");
        assert_eq!(c.listen, ("127.0.0.1".to_string(), 8400));
        assert_eq!(c.modems, [Modem::new("modem", "127.0.0.1", 8300)]);
        assert_eq!(c.direct, 0);
        assert_eq!(c.nets.len(), 1);
        assert_eq!(c.nets[0].name, "LA2TNET");
        assert_eq!(c.nets[0].topology.station_node("LA2T-10"), Some("LA3DDD-7"));
        assert_eq!(c.nets[0].modem_for("LA3DDD-7"), 0);
        assert_eq!(c.timers.linger_s, Timers::default().linger_s);
    }

    #[test]
    fn the_example_files_load() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let c = load(&dir.join("vardenet.toml")).unwrap();
        assert_eq!(c.node, "LA2T-7");
        assert_eq!(c.nets[0].name, "LA2TNET");
        assert_eq!(c.nets[0].topology.path("LA1AAA-7", "LA3DDD-7").unwrap(), ["LA1AAA-7", "LA2T-7", "LA3DDD-7"]);
        let c = load(&dir.join("two-radios.toml")).unwrap();
        let names: Vec<&str> = c.modems.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["vhf", "uhf"]);
        assert_eq!(c.neighbours_on(&c.nets[0], 0), ["LA1AAA-7", "LA5XYZ-7"]);
        assert_eq!(c.neighbours_on(&c.nets[0], 1), ["LA3DDD-7"]);
    }

    #[test]
    fn addresses_and_timers() {
        let text = format!("listen = \"0.0.0.0:9000\"\nmodem = \"pi.local:8310\"\n{INLINE}\n[timers]\nlinger = 5\n");
        let c = parse(&text, Path::new(".")).unwrap();
        assert_eq!(c.listen, ("0.0.0.0".to_string(), 9000));
        assert_eq!(
            c.modems,
            [Modem { name: "modem".into(), host: "pi.local".into(), cmd_port: 8310, data_port: 8311 }]
        );
        assert_eq!(c.timers.linger_s, 5.0);
        assert!(err(&format!("listen = \"8400\"\n{INLINE}")).contains("host:port"));
        assert!(err(&format!("modem = \"localhost:65535\"\n{INLINE}")).contains("host:port"));
        assert!(err(&format!("{INLINE}\n[timers]\nstall = 0\n")).contains("timers.stall"));
    }

    /// Two radios: the file's order is kept, a net names its modem, and single
    /// neighbours can be on another one.
    const TWO_RADIOS: &str = r#"
node = "LA2T-7"
direct = "uhf"

[modem.vhf]
address = "127.0.0.1:8300"
[modem.uhf]
address = "127.0.0.1:8310"
[modem.hf]
address = "pi.local:8300"

[net.LA2TNET]
links = ["LA1AAA-7 - LA2T-7 - LA3DDD-7", "LA2T-7 - LA5XYZ-7"]
modem = "uhf"
neighbours = { "la3ddd-7" = "vhf" }

[net.HFNET]
links = ["LA2T-7 - LA8HF-7"]
modem = "hf"

[net.OTHER]
links = ["LA2T-7 - LA9OO-7"]
"#;

    #[test]
    fn several_modems() {
        let c = parse(TWO_RADIOS, Path::new(".")).unwrap();
        // "vhf" comes first in the file, though not in the alphabet.
        assert_eq!(
            c.modems,
            [
                Modem::new("vhf", "127.0.0.1", 8300),
                Modem::new("uhf", "127.0.0.1", 8310),
                Modem::new("hf", "pi.local", 8300)
            ]
        );
        assert_eq!(c.direct, 1);
        let net = |name: &str| c.nets.iter().find(|n| n.name == name).unwrap();
        assert_eq!(net("LA2TNET").modem_for("LA1AAA-7"), 1);
        assert_eq!(net("LA2TNET").modem_for("LA5XYZ-7"), 1);
        assert_eq!(net("LA2TNET").modem_for("LA3DDD-7"), 0);
        assert_eq!(net("HFNET").modem_for("LA8HF-7"), 2);
        // No modem named: the first one.
        assert_eq!(net("OTHER").modem_for("LA9OO-7"), 0);
        assert_eq!(c.neighbours_on(net("LA2TNET"), 1), ["LA1AAA-7", "LA5XYZ-7"]);
        assert_eq!(c.neighbours_on(net("LA2TNET"), 2), [] as [&str; 0]);
        let n = c.node_config();
        assert_eq!((n.modems, n.direct), (vec!["vhf".to_string(), "uhf".into(), "hf".into()], 1));
        // Without `direct`, the first modem takes the direct calls.
        assert_eq!(parse(&TWO_RADIOS.replace("direct = \"uhf\"", ""), Path::new(".")).unwrap().direct, 0);
    }

    #[test]
    fn modem_errors() {
        let with = |from: &str, to: &str| {
            assert!(TWO_RADIOS.contains(from), "{from}");
            err(&TWO_RADIOS.replace(from, to))
        };
        assert!(with("direct = \"uhf\"", "direct = \"UHF\"")
            .contains("direct = \"UHF\": no such modem (there is vhf, uhf, hf)"));
        assert!(with("modem = \"hf\"", "modem = \"lf\"").contains("net.HFNET.modem = \"lf\": no such modem"));
        assert!(with("= \"vhf\" }", "= \"lf\" }").contains("net.LA2TNET.neighbours.la3ddd-7 = \"lf\": no such modem"));
        assert!(with("\"la3ddd-7\" =", "\"LA8HF-7\" =").contains("net.LA2TNET.neighbours.LA8HF-7: not a neighbour"));
        assert!(with("\"la3ddd-7\" = \"vhf\"", "\"la3ddd-7\" = \"vhf\", \"LA3DDD-7\" = \"uhf\"").contains("twice"));
        // The data port of one modem is the command port of another.
        assert!(with("127.0.0.1:8310", "127.0.0.1:8301").contains("modem vhf is on these ports"));
        assert!(with("127.0.0.1:8310", "127.0.0.1:8299").contains("modem vhf is on these ports"));
        assert!(with("127.0.0.1:8310", "LocalHost:8300").contains("modem vhf is on these ports"));
        assert!(with("127.0.0.1:8310", "127.0.0.1:8401").contains("the program connects on these ports"));
        assert!(with("127.0.0.1:8310", "127.0.0.1:8399").contains("the program connects on these ports"));
        // Listening on every address takes the port on this machine's own ones.
        let everywhere = |host: &str| {
            format!("listen = \"{host}:8400\"\n{}", TWO_RADIOS.replace("127.0.0.1:8310", "localhost:8400"))
        };
        assert!(err(&everywhere("0.0.0.0")).contains("the program connects on these ports"));
        assert!(err(&everywhere("[::]")).contains("the program connects on these ports"));
        let far = format!("listen = \"0.0.0.0:8400\"\n{}", TWO_RADIOS.replace("127.0.0.1:8310", "pi.local:8400"));
        assert_eq!(parse(&far, Path::new(".")).unwrap().modems.len(), 3);
        // The same ports on another machine are another modem.
        assert_eq!(
            parse(&TWO_RADIOS.replace("127.0.0.1:8310", "pi.local:8400"), Path::new(".")).unwrap().modems.len(),
            3
        );
        // The address alone, without a table.
        let short = "node = \"LA2T-7\"\nmodem = { vhf = \"h1:8300\", uhf = \"h2:8300\" }\n[net.TESTNET]\nlinks = [\"LA2T-7 - B1B\"]";
        assert_eq!(
            parse(short, Path::new(".")).unwrap().modems,
            [Modem::new("vhf", "h1", 8300), Modem::new("uhf", "h2", 8300)]
        );
        assert!(with("127.0.0.1:8310", "127.0.0.1").contains("modem.uhf.address = \"127.0.0.1\": write host:port"));
        assert!(with("[modem.uhf]", "[modem.\"u h f\"]").contains("modem name"));
        assert!(with("address = \"pi.local:8300\"", "adress = \"pi.local:8300\"").contains("adress"));
        assert!(err("node = \"LA2T-7\"\nmodem = 8300\n[net.TESTNET]\nlinks = [\"LA2T-7 - B1B\"]").contains("host:port"));
        assert!(
            err("node = \"LA2T-7\"\nmodem = {}\n[net.TESTNET]\nlinks = [\"LA2T-7 - B1B\"]").contains("[modem.NAME]")
        );
        // The net file is the same at every node: which modem is not its business.
        let in_file = "links = [\"LA2T-7 - B1B\"]\nmodem = \"vhf\"";
        assert!(toml::from_str::<RawNetFile>(in_file).err().unwrap().to_string().contains("modem"));
    }

    #[test]
    fn errors_say_what_is_wrong() {
        assert!(err("node = \"LA2T_7\"\n[net.X1X]\nlinks = [\"A1A - B1B\"]").contains("not a valid call sign"));
        assert!(err("node = \"LA2T-7\"").contains("no net"));
        assert!(err("node = \"LA2T-7\"\n[net.AB]\nlinks = [\"LA2T-7 - B1B\"]").contains("net name"));
        assert!(err("node = \"LA2T-7\"\n[net.TESTNET]\nlinks = [\"A1A - B1B\"]").contains("not in its links"));
        assert!(err("node = \"LA2T-7\"\n[net.TESTNET]").contains("needs file or links"));
        assert!(err("node = \"LA2T-7\"\n[net.TESTNET]\nfile = \"x.toml\"\nlinks = []").contains("either file or"));
        assert!(err("node = \"LA2T-7\"\n[net.TESTNET]\nfile = \"no-such-file.toml\"").contains("no-such-file.toml"));
        assert!(err("node = \"LA2T-7\"\nnoed = 1\n[net.TESTNET]\nlinks = [\"LA2T-7 - B1B\"]").contains("noed"));
        let station =
            "node = \"LA2T-7\"\n[net.TESTNET]\nlinks = [\"LA2T-7 - B1B\"]\n[net.TESTNET.stations]\nC1C = \"D1D\"";
        assert!(err(station).contains("not in any link"));
        let twice = "node = \"LA2T-7\"
[net.TESTNET]
links = [\"LA2T-7 - B1B\"]
[net.testnet]
links = [\"LA2T-7 - B1B\"]";
        assert!(err(twice).contains("defined twice"));
    }
}
