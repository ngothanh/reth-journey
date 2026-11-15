use crate::sync::{AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use concurrent_utils::CachePadded;
use std::cmp::max;
use std::mem::take;

pub(crate) const THRESHOLD_FLOOR: isize = 1000;
pub(crate) const PERIOD_NS: usize = 2000_000_000;

pub(crate) const TOO_LARGE: isize = 100_000;

pub struct Round {
    taken: isize,
}

pub struct Trigger {
    count: CachePadded<AtomicIsize>,
    due: CachePadded<AtomicU64>,
    owned_rounds: CachePadded<AtomicUsize>,
    too_large: AtomicUsize,
    period: u64,
}

impl Trigger {
    fn new(period: u64) -> Self {
        Self {
            count: CachePadded::new(AtomicIsize::new(0)),
            due: CachePadded::new(AtomicU64::new(0)),
            owned_rounds: CachePadded::new(AtomicUsize::new(0)),
            too_large: AtomicUsize::new(0),
            period,
        }
    }

    fn on_retire(&self, num: isize, threshold: isize, now: impl FnOnce() -> u64) -> Option<Round> {
        let threshold = max(THRESHOLD_FLOOR, threshold);
        if self.count.load(Ordering::Relaxed) > TOO_LARGE {
            self.too_large.fetch_add(1, Ordering::Relaxed);
        }

        let mut count = self.count.load(Ordering::Relaxed);
        while count >= threshold {
            match self
                .count
                .compare_exchange_weak(count, 0, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => {
                    let now = now();
                    return self.own(count, now);
                }

                Err(c) => {
                    count = c;
                }
            }
        }

        let now = now();
        let due = self.due.load(Ordering::Relaxed);
        if now > due {
            if self
                .due
                .compare_exchange(due, now + self.period, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                let taken = self.count.swap(0, Ordering::Relaxed);
                if taken < 0 {
                    self.count.store(count + taken, Ordering::Relaxed);
                    return None;
                }
                return self.own(count, now);
            }
        }

        None
    }

    pub(crate) fn take_now(&self, now: impl FnOnce() -> u64) -> Option<Round> {
        let taken = self.count.swap(0, Ordering::Relaxed);
        if taken <= 0 {
            self.count.fetch_add(taken, Ordering::Relaxed);
            return None;
        }

        let now = now();
        self.own(taken, now)
    }

    pub(crate) fn end_round(&self, round: Round, freed: isize) {
        self.count.fetch_add(round.taken - freed, Ordering::Relaxed);
        self.owned_rounds.fetch_sub(1, Ordering::Relaxed);
    }

    pub(crate) fn owned_rounds(&self) -> usize {
        self.owned_rounds.load(Ordering::Relaxed)
    }

    fn own(&self, taken: isize, now: u64) -> Option<Round> {
        self.due.store(now + self.period, Ordering::Relaxed);
        self.owned_rounds.fetch_add(1, Ordering::Relaxed);
        Some(Round { taken })
    }
}
