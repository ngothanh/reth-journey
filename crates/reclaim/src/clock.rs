//! The real clock for the time trigger.
//!
//! The `Trigger` never reads a clock itself: it is handed one (`now: impl FnOnce() -> u64`),
//! so tests can drive time by hand instead of sleeping 2 s. This is the one production
//! code passes.

use std::sync::OnceLock;
use std::time::Instant;

/// Nanoseconds since the first call in this process. Monotonic: never goes backwards,
/// unlike wall-clock time, which an NTP adjustment can move.
///
/// Measured from a process-wide start rather than from the Unix epoch because `Instant`
/// has no absolute value, only differences. A `u64` of nanoseconds lasts ≈ 584 years.
pub(crate) fn now_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_nanos() as u64
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::now_ns;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn never_goes_backwards() {
        let mut last = now_ns();
        for _ in 0..10_000 {
            let now = now_ns();
            assert!(now >= last, "clock went backwards: {last} → {now}");
            last = now;
        }
    }

    #[test]
    fn advances_by_at_least_the_time_slept() {
        let before = now_ns();
        sleep(Duration::from_millis(5));
        let after = now_ns();
        assert!(after - before >= 5_000_000, "only {} ns passed", after - before);
    }
}
