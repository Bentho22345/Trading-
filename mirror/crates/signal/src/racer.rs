//! Dedupe by signature across sources. Each signature can pass at most twice:
//! once as a pre-execution signal and once executed (the executed copy is
//! what confirms/corrects a speculative copy). Arrival times per source are
//! kept for the source-race statistics.
use mirror_common::types::SourceKind;
use solana_sdk::signature::Signature;
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    PreExec,
    Executed,
}

#[derive(Debug, Clone)]
pub struct Race {
    pub winner: SourceKind,
    pub first_ns: u64,
    pub arrivals: Vec<(SourceKind, u64)>,
}

pub struct Racer {
    ttl_ns: u64,
    seen: HashMap<(Signature, Stage), Race>,
    order: VecDeque<(u64, Signature, Stage)>,
    pub wins: HashMap<SourceKind, u64>,
    pub arrivals: HashMap<SourceKind, u64>,
}

impl Racer {
    pub fn new(ttl_secs: u64) -> Self {
        Racer { ttl_ns: ttl_secs * 1_000_000_000, seen: HashMap::new(), order: VecDeque::new(), wins: HashMap::new(), arrivals: HashMap::new() }
    }

    /// True if this is the first arrival for (sig, stage): process it.
    pub fn admit(&mut self, sig: Signature, stage: Stage, src: SourceKind, now_ns: u64) -> bool {
        self.expire(now_ns);
        *self.arrivals.entry(src).or_default() += 1;
        match self.seen.get_mut(&(sig, stage)) {
            Some(r) => {
                if !r.arrivals.iter().any(|(s, _)| *s == src) {
                    r.arrivals.push((src, now_ns.saturating_sub(r.first_ns)));
                }
                false
            }
            None => {
                self.seen.insert((sig, stage), Race { winner: src, first_ns: now_ns, arrivals: vec![(src, 0)] });
                self.order.push_back((now_ns, sig, stage));
                *self.wins.entry(src).or_default() += 1;
                true
            }
        }
    }

    pub fn race(&self, sig: &Signature, stage: Stage) -> Option<&Race> {
        self.seen.get(&(*sig, stage))
    }

    fn expire(&mut self, now_ns: u64) {
        while let Some(&(t, sig, st)) = self.order.front() {
            if now_ns.saturating_sub(t) <= self.ttl_ns {
                break;
            }
            self.order.pop_front();
            self.seen.remove(&(sig, st));
        }
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_wins_and_expires() {
        let mut r = Racer::new(1);
        let s = Signature::from([7u8; 64]);
        assert!(r.admit(s, Stage::PreExec, SourceKind::Preconf, 0));
        assert!(!r.admit(s, Stage::PreExec, SourceKind::Shreds, 5));
        assert!(r.admit(s, Stage::Executed, SourceKind::Grpc, 10));
        assert!(!r.admit(s, Stage::Executed, SourceKind::HeliusWs, 30));
        let race = r.race(&s, Stage::Executed).unwrap();
        assert_eq!(race.winner, SourceKind::Grpc);
        assert_eq!(race.arrivals, vec![(SourceKind::Grpc, 0), (SourceKind::HeliusWs, 20)]);
        // after TTL the signature is forgotten
        assert!(r.admit(s, Stage::PreExec, SourceKind::Shreds, 2_000_000_000));
        assert_eq!(r.len(), 1);
    }
}
