//! Monotonic nanosecond clock for latency stamps. One process-wide anchor so
//! stamps from different threads are comparable.
use std::sync::OnceLock;
use std::time::Instant;

static ANCHOR: OnceLock<(Instant, i64)> = OnceLock::new();

fn anchor() -> &'static (Instant, i64) {
    ANCHOR.get_or_init(|| {
        let wall = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
        (Instant::now(), wall)
    })
}

/// Monotonic nanoseconds since process start.
#[inline]
pub fn now_ns() -> u64 {
    anchor().0.elapsed().as_nanos() as u64
}

/// Wall-clock unix nanoseconds derived from the monotonic clock (stable
/// within a run, immune to NTP steps).
#[inline]
pub fn wall_ns() -> i64 {
    let a = anchor();
    a.1 + a.0.elapsed().as_nanos() as i64
}

#[inline]
pub fn wall_ms() -> i64 {
    wall_ns() / 1_000_000
}
