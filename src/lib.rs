//! VardeNet: a store-and-forward network layer above the VardeFM modem.
//!
//! A session between two stations is a virtual circuit. Its bytes are cut into
//! frames that move one hop at a time, in ordinary VardeFM sessions between
//! neighbouring nodes. See README.md for the picture and the configuration.
//!
//! - [`node`] is the whole protocol as a state machine without sockets or clock.
//! - [`net`] connects it to the local program and to the modem over TCP.

pub mod circuit;
pub mod config;
pub mod frame;
pub mod host;
pub mod net;
pub mod node;
pub mod topology;

/// What `VERSION` answers.
pub const VERSION: &str = concat!("VardeNet ", env!("CARGO_PKG_VERSION"));
