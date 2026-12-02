//! Telemetry: per-stage latency histograms, counters and a minimal
//! Prometheus text endpoint (bound to localhost by default). Recording is a
//! short mutex hold on a pre-allocated histogram; nothing here allocates per
//! event after warm-up except label maps on first use.
pub mod logging;

use hdrhistogram::Histogram;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Pipeline stages measured in nanoseconds (spec §5.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// Frame received → decoded TradeEvent.
    Decode,
    /// Decoded → sized + risk-checked.
    Size,
    /// Sized → signed transaction bytes.
    Sign,
    /// Signed → first sender accepted.
    Send,
    /// Received → first send (the number that matters).
    RecvToSend,
    /// Leader slot → our landed slot (in slots, not ns).
    SlotDelta,
}

impl Stage {
    pub const ALL: [Stage; 6] = [Stage::Decode, Stage::Size, Stage::Sign, Stage::Send, Stage::RecvToSend, Stage::SlotDelta];
    pub fn name(&self) -> &'static str {
        match self {
            Stage::Decode => "decode",
            Stage::Size => "size",
            Stage::Sign => "sign",
            Stage::Send => "send",
            Stage::RecvToSend => "recv_to_send",
            Stage::SlotDelta => "slot_delta",
        }
    }
}

pub struct Metrics {
    hist: BTreeMap<Stage, Mutex<Histogram<u64>>>,
    counters: Mutex<BTreeMap<String, Arc<AtomicU64>>>,
    gauges: Mutex<BTreeMap<String, Arc<AtomicU64>>>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        let mut hist = BTreeMap::new();
        for s in Stage::ALL {
            // 1 ns .. 60 s, 3 significant digits.
            hist.insert(s, Mutex::new(Histogram::new_with_bounds(1, 60_000_000_000, 3).unwrap()));
        }
        Metrics { hist, counters: Mutex::new(BTreeMap::new()), gauges: Mutex::new(BTreeMap::new()) }
    }

    pub fn record(&self, s: Stage, v: u64) {
        if let Some(h) = self.hist.get(&s) {
            let _ = h.lock().record(v.max(1));
        }
    }

    pub fn quantile(&self, s: Stage, q: f64) -> u64 {
        self.hist.get(&s).map(|h| h.lock().value_at_quantile(q)).unwrap_or(0)
    }
    pub fn count(&self, s: Stage) -> u64 {
        self.hist.get(&s).map(|h| h.lock().len()).unwrap_or(0)
    }

    /// Counter handle; keep it to avoid the map lookup on hot paths.
    pub fn counter(&self, name: &str) -> Arc<AtomicU64> {
        self.counters.lock().entry(sanitize(name)).or_insert_with(|| Arc::new(AtomicU64::new(0))).clone()
    }
    pub fn inc(&self, name: &str) {
        self.counter(name).fetch_add(1, Ordering::Relaxed);
    }
    pub fn gauge(&self, name: &str) -> Arc<AtomicU64> {
        self.gauges.lock().entry(sanitize(name)).or_insert_with(|| Arc::new(AtomicU64::new(0))).clone()
    }
    pub fn set_gauge(&self, name: &str, v: u64) {
        self.gauge(name).store(v, Ordering::Relaxed);
    }

    /// Prometheus text exposition format.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (s, h) in &self.hist {
            let h = h.lock();
            let n = format!("mirror_{}", s.name());
            let unit = if *s == Stage::SlotDelta { "slots" } else { "ns" };
            let _ = writeln!(out, "# TYPE {n}_{unit} summary");
            for q in [0.5, 0.9, 0.99, 0.999] {
                let _ = writeln!(out, "{n}_{unit}{{quantile=\"{q}\"}} {}", h.value_at_quantile(q));
            }
            let _ = writeln!(out, "{n}_{unit}_count {}", h.len());
        }
        for (k, v) in self.counters.lock().iter() {
            let _ = writeln!(out, "# TYPE mirror_{k} counter\nmirror_{k} {}", v.load(Ordering::Relaxed));
        }
        for (k, v) in self.gauges.lock().iter() {
            let _ = writeln!(out, "# TYPE mirror_{k} gauge\nmirror_{k} {}", v.load(Ordering::Relaxed));
        }
        out
    }
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect()
}

/// Serve `/metrics` on `bind` (plain HTTP/1.1, read-only). Runs on the
/// non-hot-path runtime.
pub async fn serve_prometheus(bind: String, m: Arc<Metrics>) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, "prometheus listening");
    loop {
        let (mut s, _) = l.accept().await?;
        let m = m.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let (code, body) = if req.starts_with("GET /metrics") { ("200 OK", m.render()) } else { ("404 Not Found", String::new()) };
            let resp = format!("HTTP/1.1 {code}\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = s.write_all(resp.as_bytes()).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_and_renders() {
        let m = Metrics::new();
        for v in 1..=1000u64 {
            m.record(Stage::RecvToSend, v * 1000);
        }
        assert!((490_000..=510_000).contains(&m.quantile(Stage::RecvToSend, 0.5)));
        m.inc("copies total");
        m.set_gauge("open_positions", 3);
        let r = m.render();
        assert!(r.contains("mirror_recv_to_send_ns_count 1000"));
        assert!(r.contains("mirror_copies_total 1"));
        assert!(r.contains("mirror_open_positions 3"));
    }
}
