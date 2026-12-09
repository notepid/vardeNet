//! A circuit as one node sees it: two ends, and for each end that is another
//! node, the frames that node has not yet taken over.

use crate::frame::{CircuitId, Item};
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Side {
    /// The program attached to this node.
    Local,
    /// A neighbouring node.
    Peer(String),
}

/// One end of a circuit at this node.
#[derive(Clone, Debug)]
pub struct End {
    pub side: Side,
    /// For a neighbour: which of this node's modems reaches it.
    pub modem: usize,
    /// Numbered items the peer has not acknowledged; the first has number `acked`.
    out: VecDeque<Item>,
    acked: u32,
    /// The next number to write in the current session.
    sent: u32,
    /// The next number expected from the peer.
    pub recv_next: u32,
    /// A RESET the peer has not acknowledged. It replaces the queue.
    pub reset: Option<u8>,
    reset_sent: bool,
    /// A CLOSE or RESET is on its way to this side: nothing more is queued for it.
    pub closed: bool,
    /// Nothing more will pass between us and this side.
    pub finished: bool,
    /// When the queue last started to wait or shrank: the base of the stall timer,
    /// and "how long has this been waiting" for the scheduler.
    pub progress_at: f64,
    /// Something was written to this peer in a session.
    pub ever_sent: bool,
    /// Next hops given up on for this circuit.
    pub tried: Vec<String>,
    /// Data bytes in `out`.
    pub data_bytes: usize,
}

impl End {
    pub fn new(side: Side, now: f64) -> Self {
        Self {
            side,
            modem: 0,
            out: VecDeque::new(),
            acked: 0,
            sent: 0,
            recv_next: 0,
            reset: None,
            reset_sent: false,
            closed: false,
            finished: false,
            progress_at: now,
            ever_sent: false,
            tried: Vec::new(),
            data_bytes: 0,
        }
    }

    /// A local end that never had a program: the circuit ends here unanswered.
    pub fn nobody(now: f64) -> Self {
        Self { finished: true, ..Self::new(Side::Local, now) }
    }

    /// The neighbour `call`, reached on modem `modem`.
    pub fn to_peer(call: &str, modem: usize, now: f64) -> Self {
        Self { modem, ..Self::new(Side::Peer(call.to_string()), now) }
    }

    pub fn is_peer(&self, call: &str) -> bool {
        matches!(&self.side, Side::Peer(p) if p == call)
    }

    /// This end is the neighbour `call` on modem `modem`.
    pub fn is_link(&self, modem: usize, call: &str) -> bool {
        self.modem == modem && self.is_peer(call)
    }

    pub fn peer(&self) -> Option<&str> {
        match &self.side {
            Side::Peer(p) => Some(p),
            Side::Local => None,
        }
    }

    /// Queue an item for the peer. Ignored once the end is closed.
    pub fn push(&mut self, now: f64, item: Item) {
        if self.closed || self.finished {
            return;
        }
        if self.out.is_empty() {
            self.progress_at = now;
        }
        if let Item::Data(d) = &item {
            self.data_bytes += d.len();
        }
        self.closed = matches!(item, Item::Close);
        self.out.push_back(item);
    }

    /// Something still has to reach the peer, or to be acknowledged by it.
    pub fn pending(&self) -> bool {
        !self.finished && (!self.out.is_empty() || self.reset.is_some())
    }

    /// Something has not been written in the current session.
    pub fn unsent(&self) -> bool {
        if self.finished {
            return false;
        }
        match self.reset {
            Some(_) => !self.reset_sent,
            None => (self.sent - self.acked) < self.out.len() as u32,
        }
    }

    /// The RESET to write now, once per session.
    pub fn take_reset(&mut self) -> Option<u8> {
        let reason = self.reset.filter(|_| !self.finished && !self.reset_sent)?;
        self.reset_sent = true;
        self.ever_sent = true;
        Some(reason)
    }

    /// The next numbered item to write in this session.
    pub fn take_unsent(&mut self) -> Option<(u32, &Item)> {
        if self.finished || self.reset.is_some() {
            return None;
        }
        let item = self.out.get((self.sent - self.acked) as usize)?;
        self.sent += 1;
        self.ever_sent = true;
        Some((self.sent - 1, item))
    }

    /// The first queued item, if the peer has acknowledged nothing yet.
    pub fn first_unacked(&self) -> Option<&Item> {
        if self.acked == 0 {
            self.out.front()
        } else {
            None
        }
    }

    /// The peer holds everything below `n`. Returns true if that includes our CLOSE.
    pub fn ack(&mut self, now: f64, n: u32) -> bool {
        let mut close = false;
        while self.acked < n {
            let Some(item) = self.out.pop_front() else { break };
            match item {
                Item::Data(d) => self.data_bytes -= d.len(),
                Item::Close => close = true,
                _ => {}
            }
            self.acked += 1;
            self.progress_at = now;
        }
        self.sent = self.sent.max(self.acked);
        close
    }

    /// A new session with the peer: everything unacknowledged is written again.
    pub fn new_session(&mut self) {
        self.sent = self.acked;
        self.reset_sent = false;
    }

    /// Drop the queue and tell the peer the circuit is broken. A second call
    /// changes nothing, so the stall timer of the first RESET keeps running.
    pub fn abort(&mut self, now: f64, reason: u8) {
        if self.finished || self.reset.is_some() {
            return;
        }
        if !self.ever_sent && self.recv_next == 0 {
            // The peer has never heard of the circuit: nothing to tell it.
            return self.finish();
        }
        self.out.clear();
        self.data_bytes = 0;
        self.sent = self.acked;
        self.reset = Some(reason);
        self.reset_sent = false;
        self.closed = true;
        self.progress_at = now;
    }

    pub fn finish(&mut self) {
        self.out.clear();
        self.data_bytes = 0;
        self.reset = None;
        self.closed = true;
        self.finished = true;
    }
}

/// End 0 is towards the caller, end 1 towards the called station.
#[derive(Clone, Debug)]
pub struct Circuit {
    pub id: CircuitId,
    pub net: String,
    pub source: String,
    pub target: String,
    pub ends: [End; 2],
    /// When something last moved on the circuit.
    pub last_activity: f64,
}

impl Circuit {
    /// Which end is the node `peer` on modem `modem`.
    pub fn end_of(&self, modem: usize, peer: &str) -> Option<usize> {
        self.ends.iter().position(|e| e.is_link(modem, peer))
    }

    pub fn local_end(&self) -> Option<usize> {
        self.ends.iter().position(|e| e.side == Side::Local)
    }

    pub fn finished(&self) -> bool {
        self.ends.iter().all(|e| e.finished)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Item {
        Item::Data(vec![7; n])
    }

    #[test]
    fn numbering_and_acknowledgement() {
        let mut e = End::new(Side::Peer("LA2T-7".into()), 0.0);
        assert!(!e.pending() && !e.unsent());
        e.push(1.0, data(10));
        e.push(2.0, data(20));
        assert_eq!(e.progress_at, 1.0, "waiting since the first item");
        assert_eq!(e.data_bytes, 30);
        assert_eq!(e.take_unsent().map(|(n, _)| n), Some(0));
        assert_eq!(e.take_unsent().map(|(n, _)| n), Some(1));
        assert!(e.take_unsent().is_none());
        assert!(e.pending() && !e.unsent());

        assert!(!e.ack(3.0, 1));
        assert_eq!((e.data_bytes, e.progress_at), (20, 3.0));
        // The session drops: the unacknowledged item goes out again, with its number.
        e.new_session();
        assert!(e.unsent());
        assert_eq!(e.take_unsent().map(|(n, _)| n), Some(1));
        // An old acknowledgement changes nothing; one past the end stops at the end.
        assert!(!e.ack(4.0, 1));
        assert!(!e.ack(5.0, 99));
        assert!(!e.pending());
        assert_eq!(e.data_bytes, 0);
    }

    #[test]
    fn close_ends_the_queue() {
        let mut e = End::new(Side::Peer("LA2T-7".into()), 0.0);
        e.push(0.0, data(5));
        e.push(0.0, Item::Close);
        e.push(0.0, data(5));
        assert_eq!(e.data_bytes, 5, "nothing is queued after CLOSE");
        assert!(!e.ack(1.0, 1));
        assert!(e.ack(1.0, 2));
    }

    #[test]
    fn abort_replaces_the_queue() {
        let mut e = End::new(Side::Peer("LA2T-7".into()), 0.0);
        e.push(0.0, data(5));
        e.take_unsent();
        e.abort(1.0, 3);
        assert!(e.pending() && e.unsent());
        assert!(e.take_unsent().is_none());
        assert_eq!(e.take_reset(), Some(3));
        assert_eq!(e.take_reset(), None, "once per session");
        assert!(e.pending() && !e.unsent());
        e.new_session();
        assert_eq!(e.take_reset(), Some(3));
        e.finish();
        assert!(!e.pending());
    }
}
