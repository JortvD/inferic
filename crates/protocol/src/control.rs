use std::collections::VecDeque;

pub const PLANNED_DRAIN_HEADER: &str = "inferic-worker-planned-drain";
pub const SESSION_HEADER: &str = "inferic-worker-session";
pub const ACTIVE_GRACE_SECS: u64 = 30;
// Cold Qwen4 startup includes VM boot, weight transfer and graph capture.
pub const WORKER_STARTUP_TIMEOUT_SECS: u64 = 18 * 60;

const MAX_REPLAY_BYTES: usize = 96 * 1024 * 1024;
const MAX_REPLAY_MESSAGES: usize = 4096;

#[derive(Default)]
pub struct Outbox {
    sent: u64,
    acknowledged: u64,
    bytes: usize,
    pending: VecDeque<(u64, String)>,
}

impl Outbox {
    pub fn next(&self) -> u64 {
        self.sent + 1
    }

    pub fn push(&mut self, sequence: u64, message: String) -> bool {
        if sequence != self.next()
            || self.pending.len() >= MAX_REPLAY_MESSAGES
            || self.bytes.saturating_add(message.len()) > MAX_REPLAY_BYTES
        {
            return false;
        }
        self.sent = sequence;
        self.bytes += message.len();
        self.pending.push_back((sequence, message));
        true
    }

    pub fn acknowledge(&mut self, end: u64) -> bool {
        if end > self.sent {
            return false;
        }
        if end <= self.acknowledged {
            return true;
        }
        while self
            .pending
            .front()
            .is_some_and(|(sequence, _)| *sequence <= end)
        {
            let (_, message) = self.pending.pop_front().unwrap();
            self.bytes -= message.len();
        }
        self.acknowledged = end;
        true
    }

    pub fn replay(&self) -> impl Iterator<Item = &str> {
        self.pending.iter().map(|(_, message)| message.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_only_unacknowledged_messages_and_rejects_future_acknowledgements() {
        let mut outbox = Outbox::default();
        for message in ["first", "second", "third"] {
            assert!(outbox.push(outbox.next(), message.into()));
        }
        assert!(!outbox.acknowledge(4));
        assert!(outbox.acknowledge(2));
        assert!(outbox.acknowledge(1));
        assert_eq!(outbox.replay().collect::<Vec<_>>(), ["third"]);
        assert_eq!(outbox.next(), 4);
    }
}
