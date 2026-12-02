//! Per-source health: last slot seen, frames, drops, last frame time. A
//! source lagging the best tip by more than `max_lag` slots is unhealthy
//! (the core alerts; the racer simply ignores it by virtue of losing).
use mirror_common::clock::now_ns;
use mirror_common::events::SourceStatus;
use mirror_common::types::SourceKind;
use parking_lot::Mutex;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone)]
struct Entry {
    last_slot: u64,
    frames: u64,
    dropped: u64,
    last_frame_ns: u64,
    connected: bool,
}

#[derive(Debug, Default)]
pub struct Health {
    m: Mutex<BTreeMap<SourceKind, Entry>>,
}

impl Health {
    pub fn slot(&self, s: SourceKind, slot: u64) {
        let mut m = self.m.lock();
        let e = m.entry(s).or_default();
        e.last_slot = e.last_slot.max(slot);
    }
    pub fn frame(&self, s: SourceKind) {
        let mut m = self.m.lock();
        let e = m.entry(s).or_default();
        e.frames += 1;
        e.last_frame_ns = now_ns();
    }
    pub fn dropped(&self, s: SourceKind) {
        self.m.lock().entry(s).or_default().dropped += 1;
    }
    pub fn connected(&self, s: SourceKind, up: bool) {
        self.m.lock().entry(s).or_default().connected = up;
    }

    pub fn snapshot(&self, max_lag: u64, wins: &dyn Fn(SourceKind) -> (u64, u64)) -> Vec<SourceStatus> {
        let m = self.m.lock();
        let tip = m.values().map(|e| e.last_slot).max().unwrap_or(0);
        let now = now_ns();
        m.iter()
            .map(|(k, e)| {
                let lag = tip as i64 - e.last_slot as i64;
                let stale = now.saturating_sub(e.last_frame_ns) > 10_000_000_000;
                let (w, a) = wins(*k);
                SourceStatus {
                    source: k.as_str().into(),
                    healthy: e.connected && !stale && lag <= max_lag as i64,
                    last_slot: e.last_slot,
                    lag_slots: lag,
                    wins: w,
                    arrivals: a,
                }
            })
            .collect()
    }
}
