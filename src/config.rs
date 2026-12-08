//! The configuration file (`vardenet.toml`) and the net files it names.

use crate::host::{norm, valid_call, valid_net_name};
use crate::node::{NodeConfig, Timers};
use crate::topology::Topology;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_LISTEN: &str = "127.0.0.1:8400";
pub const DEFAULT_MODEM: &str = "127.0.0.1:8300";

#[derive(Clone, Debug)]
pub struct Config {
    /// This node's call sign on the air.
    pub node: String,
    /// Where the local program connects: host and command port (data is one higher).
    pub listen: (String, u16),
    /// The modem's host and command port.
    pub modem: (String, u16),
    /// The modem's data port: one higher than its command port, unless a test
    /// harness hands out other ports.
    pub modem_data_port: u16,
    pub nets: Vec<(String, Topology)>,
    pub timers: Timers,
}

impl Config {
    pub fn node_config(&self) -> NodeConfig {
        NodeConfig { node: self.node.clone(), nets: self.nets.clone(), timers: self.timers.clone() }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    node: String,
    listen: Option<String>,
    modem: Option<String>,
    #[serde(default)]
    net: BTreeMap<String, RawNet>,
    #[serde(default)]
    timers: RawTimers,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNet {
    file: Option<PathBuf>,
    links: Option<Vec<String>>,
    stations: Option<BTreeMap<String, String>>,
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
    let mut nets = Vec::new();
    for (name, net) in raw.net {
        let key = format!("net.{name}");
        if !valid_net_name(&name) {
            return Err(format!("{key}: a net name is 3 to 9 characters from A-Z, 0-9, _ and -"));
        }
        let (links, stations) = match net {
            RawNet { file: Some(file), links: None, stations: None } => {
                let file = dir.join(file);
                let text = std::fs::read_to_string(&file).map_err(|e| format!("{key}: {}: {e}", file.display()))?;
                let raw: RawNetFile = toml::from_str(&text).map_err(|e| format!("{key}: {}: {e}", file.display()))?;
                (raw.links, raw.stations)
            }
            RawNet { file: None, links: Some(links), stations } => (links, stations.unwrap_or_default()),
            RawNet { file: Some(_), .. } => return Err(format!("{key}: give either file or links and stations")),
            RawNet { file: None, links: None, .. } => return Err(format!("{key}: needs file or links")),
        };
        let topology = Topology::new(&links, &stations).map_err(|e| format!("{key}: {e}"))?;
        if !topology.has_node(&node) {
            return Err(format!("{key}: this node ({node}) is not in its links"));
        }
        if nets.iter().any(|(n, _)| *n == norm(&name)) {
            return Err(format!("{key}: the net is defined twice (names differ only in case)"));
        }
        nets.push((norm(&name), topology));
    }
    if nets.is_empty() {
        return Err("no net: add a [net.NAME] table".to_string());
    }
    let modem = address("modem", raw.modem.as_deref().unwrap_or(DEFAULT_MODEM))?;
    Ok(Config {
        node,
        listen: address("listen", raw.listen.as_deref().unwrap_or(DEFAULT_LISTEN))?,
        modem_data_port: modem.1 + 1,
        modem,
        nets,
        timers,
    })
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
        assert_eq!(c.modem, ("127.0.0.1".to_string(), 8300));
        assert_eq!(c.nets.len(), 1);
        assert_eq!(c.nets[0].0, "LA2TNET");
        assert_eq!(c.nets[0].1.station_node("LA2T-10"), Some("LA3DDD-7"));
        assert_eq!(c.timers.linger_s, Timers::default().linger_s);
    }

    #[test]
    fn the_example_files_load() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let c = load(&dir.join("vardenet.toml")).unwrap();
        assert_eq!(c.node, "LA2T-7");
        assert_eq!(c.nets[0].0, "LA2TNET");
        assert_eq!(c.nets[0].1.path("LA1AAA-7", "LA3DDD-7").unwrap(), ["LA1AAA-7", "LA2T-7", "LA3DDD-7"]);
    }

    #[test]
    fn addresses_and_timers() {
        let text = format!("listen = \"0.0.0.0:9000\"\nmodem = \"pi.local:8310\"\n{INLINE}\n[timers]\nlinger = 5\n");
        let c = parse(&text, Path::new(".")).unwrap();
        assert_eq!(c.listen, ("0.0.0.0".to_string(), 9000));
        assert_eq!(c.modem, ("pi.local".to_string(), 8310));
        assert_eq!(c.modem_data_port, 8311);
        assert_eq!(c.timers.linger_s, 5.0);
        assert!(err(&format!("listen = \"8400\"\n{INLINE}")).contains("host:port"));
        assert!(err(&format!("modem = \"localhost:65535\"\n{INLINE}")).contains("host:port"));
        assert!(err(&format!("{INLINE}\n[timers]\nstall = 0\n")).contains("timers.stall"));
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
