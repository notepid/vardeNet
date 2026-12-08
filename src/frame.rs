//! Frames exchanged between two nodes inside one modem session.
//!
//! `type u8 | length u16 (big endian) | payload`. The modem delivers the bytes of
//! a session in order and checked, so frames carry no checksum of their own.
//! A text is `length u8 | bytes`; a circuit id is the origin node's call sign
//! (text) and a `u16`.
//!
//! | Type | Frame | Payload |
//! |---|---|---|
//! | 1 | HELLO | version u8, node call |
//! | 2 | OPEN | circuit, seq u32, net, source call, target call, count u8, visited node calls |
//! | 3 | ACCEPT | circuit, seq |
//! | 5 | DATA | circuit, seq, bytes |
//! | 6 | CLOSE | circuit, seq |
//! | 7 | RESET | circuit, reason u8 |
//! | 8 | ACK | circuit, seq |
//! | 9 | IDLE | none |
//!
//! Types 4 (REJECT), 10 (RELEASE) and 11 (ROUTES) are reserved. A frame of an
//! unknown type is skipped.
//!
//! OPEN, ACCEPT, DATA and CLOSE are numbered per circuit and direction, from 0.
//! `ACK n` says "I hold everything below n". RESET is not numbered; it is
//! answered with `ACK` [`RESET_ACK`].

pub const PROTOCOL_VERSION: u8 = 1;
/// Most bytes in one DATA frame.
pub const MAX_DATA: usize = 1024;
/// The `seq` of the ACK that answers a RESET.
pub const RESET_ACK: u32 = u32::MAX;
/// Longest path an OPEN may have travelled.
pub const MAX_VISITED: usize = 16;

/// Why a circuit was reset.
pub mod reason {
    pub const NO_ROUTE: u8 = 1;
    /// The called program is not listening, is busy, or is not there.
    pub const REFUSED: u8 = 2;
    /// A hop could not be reached for too long.
    pub const STALLED: u8 = 3;
    pub const ABORTED: u8 = 4;
    /// A node's queue for the circuit grew past its limit.
    pub const OVERFLOW: u8 = 5;
    /// The node does not know the circuit (it restarted, for example).
    pub const GONE: u8 = 6;
    /// Nothing moved on the circuit for too long.
    pub const IDLE: u8 = 7;

    pub fn text(r: u8) -> &'static str {
        match r {
            NO_ROUTE => "no route",
            REFUSED => "refused",
            STALLED => "a hop is unreachable",
            ABORTED => "aborted",
            OVERFLOW => "queue full",
            GONE => "unknown circuit",
            IDLE => "idle too long",
            _ => "unknown reason",
        }
    }
}

const T_HELLO: u8 = 1;
const T_OPEN: u8 = 2;
const T_ACCEPT: u8 = 3;
const T_DATA: u8 = 5;
const T_CLOSE: u8 = 6;
const T_RESET: u8 = 7;
const T_ACK: u8 = 8;
const T_IDLE: u8 = 9;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CircuitId {
    /// The node that opened the circuit.
    pub origin: String,
    pub n: u16,
}

impl std::fmt::Display for CircuitId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#{}", self.origin, self.n)
    }
}

/// What a circuit carries, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Open {
        net: String,
        source: String,
        target: String,
        /// The nodes the OPEN has passed, origin first.
        visited: Vec<String>,
    },
    Accept,
    Data(Vec<u8>),
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    Hello {
        version: u8,
        node: String,
    },
    Item {
        id: CircuitId,
        seq: u32,
        item: Item,
    },
    Reset {
        id: CircuitId,
        reason: u8,
    },
    Ack {
        id: CircuitId,
        seq: u32,
    },
    Idle,
    /// A type this version does not know.
    Unknown(u8),
}

/// The bytes are not a frame of this protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadFrame;

fn put_text(out: &mut Vec<u8>, s: &str) {
    let b = &s.as_bytes()[..s.len().min(255)];
    out.push(b.len() as u8);
    out.extend_from_slice(b);
}

fn put_id(out: &mut Vec<u8>, id: &CircuitId) {
    put_text(out, &id.origin);
    out.extend_from_slice(&id.n.to_be_bytes());
}

/// Write the header for a payload that starts at `out.len()`, then fix the length.
fn framed(out: &mut Vec<u8>, kind: u8, payload: impl FnOnce(&mut Vec<u8>)) {
    out.push(kind);
    out.extend_from_slice(&[0, 0]);
    let start = out.len();
    payload(out);
    let len = out.len() - start;
    debug_assert!(len <= u16::MAX as usize);
    out[start - 2..start].copy_from_slice(&(len as u16).to_be_bytes());
}

/// Append one numbered frame.
pub fn encode_item(out: &mut Vec<u8>, id: &CircuitId, seq: u32, item: &Item) {
    let kind = match item {
        Item::Open { .. } => T_OPEN,
        Item::Accept => T_ACCEPT,
        Item::Data(_) => T_DATA,
        Item::Close => T_CLOSE,
    };
    framed(out, kind, |out| {
        put_id(out, id);
        out.extend_from_slice(&seq.to_be_bytes());
        match item {
            Item::Open { net, source, target, visited } => {
                put_text(out, net);
                put_text(out, source);
                put_text(out, target);
                out.push(visited.len() as u8);
                for v in visited {
                    put_text(out, v);
                }
            }
            Item::Data(d) => out.extend_from_slice(d),
            Item::Accept | Item::Close => {}
        }
    });
}

/// Append one frame.
pub fn encode(out: &mut Vec<u8>, frame: &Frame) {
    match frame {
        Frame::Hello { version, node } => framed(out, T_HELLO, |out| {
            out.push(*version);
            put_text(out, node);
        }),
        Frame::Item { id, seq, item } => encode_item(out, id, *seq, item),
        Frame::Reset { id, reason } => framed(out, T_RESET, |out| {
            put_id(out, id);
            out.push(*reason);
        }),
        Frame::Ack { id, seq } => framed(out, T_ACK, |out| {
            put_id(out, id);
            out.extend_from_slice(&seq.to_be_bytes());
        }),
        Frame::Idle => framed(out, T_IDLE, |_| {}),
        Frame::Unknown(kind) => framed(out, *kind, |_| {}),
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], BadFrame> {
        if self.0.len() < n {
            return Err(BadFrame);
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, BadFrame> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, BadFrame> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, BadFrame> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn text(&mut self) -> Result<String, BadFrame> {
        let n = self.u8()? as usize;
        let s = std::str::from_utf8(self.take(n)?).map_err(|_| BadFrame)?;
        Ok(s.to_ascii_uppercase())
    }

    fn id(&mut self) -> Result<CircuitId, BadFrame> {
        Ok(CircuitId { origin: self.text()?, n: self.u16()? })
    }

    fn end(&self) -> Result<(), BadFrame> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(BadFrame)
        }
    }
}

/// Decode the frame at the start of `buf`: the frame and how many bytes it took,
/// or `None` if it has not all arrived yet.
pub fn decode(buf: &[u8]) -> Result<Option<(Frame, usize)>, BadFrame> {
    if buf.len() < 3 {
        return Ok(None);
    }
    let len = u16::from_be_bytes([buf[1], buf[2]]) as usize;
    if buf.len() < 3 + len {
        return Ok(None);
    }
    let mut r = Reader(&buf[3..3 + len]);
    let frame = match buf[0] {
        T_HELLO => {
            let version = r.u8()?;
            let node = r.text()?;
            // A later version may add fields after these.
            Frame::Hello { version, node }
        }
        kind @ (T_OPEN | T_ACCEPT | T_DATA | T_CLOSE) => {
            let id = r.id()?;
            let seq = r.u32()?;
            let item = match kind {
                T_OPEN => {
                    let (net, source, target) = (r.text()?, r.text()?, r.text()?);
                    let count = r.u8()? as usize;
                    if count > MAX_VISITED {
                        return Err(BadFrame);
                    }
                    let visited = (0..count).map(|_| r.text()).collect::<Result<_, _>>()?;
                    r.end()?;
                    Item::Open { net, source, target, visited }
                }
                T_ACCEPT => {
                    r.end()?;
                    Item::Accept
                }
                T_DATA => {
                    if r.0.len() > MAX_DATA {
                        return Err(BadFrame);
                    }
                    Item::Data(r.0.to_vec())
                }
                _ => {
                    r.end()?;
                    Item::Close
                }
            };
            Frame::Item { id, seq, item }
        }
        T_RESET => {
            let frame = Frame::Reset { id: r.id()?, reason: r.u8()? };
            r.end()?;
            frame
        }
        T_ACK => {
            let frame = Frame::Ack { id: r.id()?, seq: r.u32()? };
            r.end()?;
            frame
        }
        T_IDLE => Frame::Idle,
        other => Frame::Unknown(other),
    };
    Ok(Some((frame, 3 + len)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> CircuitId {
        CircuitId { origin: "LA1AAA-7".into(), n: 513 }
    }

    fn samples() -> Vec<Frame> {
        vec![
            Frame::Hello { version: PROTOCOL_VERSION, node: "LA2T-7".into() },
            Frame::Item {
                id: id(),
                seq: 0,
                item: Item::Open {
                    net: "LA2TNET".into(),
                    source: "LA1AAA".into(),
                    target: "LA2T-10".into(),
                    visited: vec!["LA1AAA-7".into(), "LA2T-7".into()],
                },
            },
            Frame::Item { id: id(), seq: 0, item: Item::Accept },
            Frame::Item { id: id(), seq: 70_000, item: Item::Data((0..=255).collect()) },
            Frame::Item { id: id(), seq: 3, item: Item::Data(Vec::new()) },
            Frame::Item { id: id(), seq: 4, item: Item::Close },
            Frame::Reset { id: id(), reason: reason::NO_ROUTE },
            Frame::Ack { id: id(), seq: 5 },
            Frame::Ack { id: id(), seq: RESET_ACK },
            Frame::Idle,
        ]
    }

    #[test]
    fn round_trip() {
        for f in samples() {
            let mut bytes = Vec::new();
            encode(&mut bytes, &f);
            assert_eq!(decode(&bytes), Ok(Some((f.clone(), bytes.len()))), "{f:?}");
        }
    }

    #[test]
    fn a_stream_of_frames_split_anywhere() {
        let mut stream = Vec::new();
        for f in samples() {
            encode(&mut stream, &f);
        }
        for cut in 0..stream.len() {
            // Feed the first part, then the rest, as two reads from the socket would.
            let mut got = Vec::new();
            let mut buf = stream[..cut].to_vec();
            for part in [&stream[cut..], &[][..]] {
                while let Some((f, n)) = decode(&buf).unwrap() {
                    got.push(f);
                    buf.drain(..n);
                }
                buf.extend_from_slice(part);
            }
            assert!(buf.is_empty());
            assert_eq!(got, samples(), "cut at {cut}");
        }
    }

    #[test]
    fn incomplete_is_not_an_error() {
        let mut bytes = Vec::new();
        encode(&mut bytes, &Frame::Ack { id: id(), seq: 1 });
        for n in 0..bytes.len() {
            assert_eq!(decode(&bytes[..n]), Ok(None), "{n} bytes");
        }
    }

    #[test]
    fn unknown_type_is_skipped() {
        let bytes = [200, 0, 2, 9, 9, T_IDLE, 0, 0];
        assert_eq!(decode(&bytes), Ok(Some((Frame::Unknown(200), 5))));
        assert_eq!(decode(&bytes[5..]), Ok(Some((Frame::Idle, 3))));
    }

    #[test]
    fn bad_payloads() {
        // ACK cut short inside its payload.
        assert_eq!(decode(&[T_ACK, 0, 2, 1, b'A']), Err(BadFrame));
        // CLOSE with bytes after the sequence number.
        let mut close = Vec::new();
        encode(&mut close, &Frame::Item { id: id(), seq: 1, item: Item::Close });
        close.push(0);
        let len = (close.len() - 3) as u16;
        close[1..3].copy_from_slice(&len.to_be_bytes());
        assert_eq!(decode(&close), Err(BadFrame));
        // DATA longer than MAX_DATA.
        let mut data = vec![T_DATA, 0, 0, 3, b'A', b'1', b'A', 0, 1, 0, 0, 0, 0];
        data.extend_from_slice(&[0; MAX_DATA + 1]);
        let len = (data.len() - 3) as u16;
        data[1..3].copy_from_slice(&len.to_be_bytes());
        assert_eq!(decode(&data), Err(BadFrame));
    }
}
