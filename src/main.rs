//! The `vardenet` command.

use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use vardenet::config::{self, Config};
use vardenet::host::norm;
use vardenet::net::Daemon;
use vardenet::topology::Topology;

#[derive(Parser)]
#[command(name = "vardenet", version, about = "Store-and-forward network layer above the VardeFM modem")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the node: serve the local program and drive the modem
    Run {
        /// Configuration file
        #[arg(long, default_value = "vardenet.toml")]
        config: PathBuf,
        /// Do not print the log
        #[arg(long)]
        quiet: bool,
    },
    /// Check the configuration and show the nets as this node understands them
    Check {
        /// Configuration file
        #[arg(long, default_value = "vardenet.toml")]
        config: PathBuf,
    },
    /// Show the path to a station or node, without touching the modem
    Route {
        /// Call sign of a station (a program) or of a node
        destination: String,
        /// Only look in this net
        #[arg(long)]
        net: Option<String>,
        /// Start from this node, not from our own
        #[arg(long)]
        from: Option<String>,
        /// Configuration file
        #[arg(long, default_value = "vardenet.toml")]
        config: PathBuf,
    },
}

fn die(message: &str) -> ! {
    eprintln!("vardenet: {message}");
    std::process::exit(2);
}

fn load(path: &Path) -> Config {
    config::load(path).unwrap_or_else(|e| die(&e))
}

/// The path from `from` to a station or node, as text.
fn route(topology: &Topology, from: &str, destination: &str) -> Result<String, String> {
    let node = topology.station_node(destination).unwrap_or(destination);
    if !topology.has_node(node) {
        return Err(format!("{destination} is not a station or node of this net"));
    }
    if !topology.has_node(from) {
        return Err(format!("{from} is not a node of this net"));
    }
    let path = topology.path(from, node).ok_or_else(|| format!("no path from {from} to {node}"))?;
    let hops = path.len() - 1;
    let mut text = path.join(" > ");
    if node != destination {
        text.push_str(&format!(" ({destination})"));
    }
    Ok(format!("{text}  [{hops} hop{}]", if hops == 1 { "" } else { "s" }))
}

fn main() {
    match Cli::parse().command {
        Command::Run { config, quiet } => {
            let cfg = load(&config);
            let daemon = Daemon::start(&cfg, quiet)
                .unwrap_or_else(|e| die(&format!("cannot listen on {}:{}: {e}", cfg.listen.0, cfg.listen.1)));
            if !quiet {
                println!("{}: node {}", vardenet::VERSION, cfg.node);
                println!("program ports: {} (commands), {} (data)", daemon.cmd_addr, daemon.data_addr);
                println!("modem: {}:{}", cfg.modem.0, cfg.modem.1);
            }
            daemon.wait();
        }
        Command::Check { config } => {
            let cfg = load(&config);
            println!("node {}", cfg.node);
            println!("program ports {}:{} and {}", cfg.listen.0, cfg.listen.1, cfg.listen.1 + 1);
            println!("modem {}:{} and {}", cfg.modem.0, cfg.modem.1, cfg.modem_data_port);
            for (name, topology) in &cfg.nets {
                println!("\nnet {name}");
                println!("  neighbours of this node: {}", topology.neighbours(&cfg.node).join(", "));
                println!("  nodes:");
                for node in topology.nodes() {
                    println!("    {node}: hears {}", topology.neighbours(node).join(", "));
                }
                println!("  stations, and the path from here:");
                for (station, _) in topology.stations() {
                    let path = route(topology, &cfg.node, station).unwrap_or_else(|e| e);
                    println!("    {station}: {path}");
                }
            }
        }
        Command::Route { destination, net, from, config } => {
            let cfg = load(&config);
            let destination = norm(&destination);
            let from = from.map_or(cfg.node.clone(), |f| norm(&f));
            let net = net.map(|n| norm(&n));
            if let Some(name) = &net {
                if !cfg.nets.iter().any(|(n, _)| n == name) {
                    die(&format!("no net {name} in {}", config.display()));
                }
            }
            let mut found = false;
            for (name, topology) in cfg.nets.iter().filter(|(n, _)| net.as_ref().is_none_or(|x| x == n)) {
                match route(topology, &from, &destination) {
                    Ok(path) => {
                        found = true;
                        println!("{name}: {path}");
                    }
                    Err(e) => eprintln!("{name}: {e}"),
                }
            }
            if !found {
                std::process::exit(1);
            }
        }
    }
}
