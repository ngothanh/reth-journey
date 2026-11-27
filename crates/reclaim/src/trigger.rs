use crate::clock::now_ns;
use crate::sync::{AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use concurrent_utils::CachePadded;
use std::cmp::max;

pub(crate) const THRESHOLD_FLOOR: isize = 1000;
pub(crate) const PERIOD_NS: u64 = 2000_000_000;

pub(crate) const TOO_LARGE: isize = 100_000;

pub struct Round {
    taken: isize,
}

impl Round {
    /// How many counted objects the owner of this round is responsible for.
    pub(crate) fn taken(&self) -> isize {
        self.taken
    }
}

pub struct Trigger {
    count: CachePadded<AtomicIsize>,
    due: CachePadded<AtomicU64>,
    owned_rounds: CachePadded<AtomicUsize>,
    too_large: AtomicUsize,
    period: u64,
}

impl Trigger {
    pub(crate) fn new(period: u64) -> Self {
        Self {
            count: CachePadded::new(AtomicIsize::new(0)),
            due: CachePadded::new(AtomicU64::new(now_ns() + period)),
            owned_rounds: CachePadded::new(AtomicUsize::new(0)),
            too_large: AtomicUsize::new(0),
            period,
        }
    }

    pub(crate) fn on_retire(
        &self,
        num: isize,
        threshold: isize,
        now: impl FnOnce() -> u64,
    ) -> Option<Round> {
        let mut count = self.count.fetch_add(num, Ordering::Relaxed) + num;
        let threshold = max(THRESHOLD_FLOOR, threshold);
        if count > TOO_LARGE {
            self.too_large.fetch_add(1, Ordering::Relaxed);
        }

        while count >= threshold {
            match self
                .count
                .compare_exchange_weak(count, 0, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => {
                    let now = now();
                    return Some(self.own(count, now));
                }

                Err(c) => {
                    count = c;
                }
            }
        }

        let due = self.due.load(Ordering::Relaxed);
        let now = now();
        if now >= due {
            if self
                .due
                .compare_exchange(due, now + self.period, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                let taken = self.count.swap(0, Ordering::Relaxed);
                return Some(self.own(taken, now));
            }
        }

        None
    }

    pub(crate) fn take_now(&self, now: impl FnOnce() -> u64) -> Round {
        let taken = self.count.swap(0, Ordering::Relaxed);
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

    fn own(&self, taken: isize, now: u64) -> Round {
        self.due.store(now + self.period, Ordering::Relaxed);
        self.owned_rounds.fetch_add(1, Ordering::Relaxed);
        Round { taken }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use crate::clock::now_ns;
    use crate::sync::Ordering;
    use crate::trigger::{Trigger, PERIOD_NS, THRESHOLD_FLOOR};
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn on_trigger_returns_a_round_if_threshold_reached() {
        //given
        let trigger = Trigger::new(PERIOD_NS);
        let threshold = THRESHOLD_FLOOR;

        //when
        let below = trigger.on_retire(THRESHOLD_FLOOR - 1, threshold, now_ns);
        let reached = trigger.on_retire(1, threshold, now_ns);

        //then
        assert!(below.is_none());
        let round = reached.unwrap();
        assert_eq!(round.taken, THRESHOLD_FLOOR);
        assert_eq!(trigger.owned_rounds(), 1);
    }

    #[test]
    fn two_threads_triggered_one_win() {
        //given
        let trigger = Arc::new(Trigger::new(PERIOD_NS));
        trigger.on_retire(THRESHOLD_FLOOR - 1, THRESHOLD_FLOOR, now_ns);

        //when
        let handles = (0..2)
            .map(|_| {
                let t = trigger.clone();
                thread::spawn(move || t.on_retire(1, THRESHOLD_FLOOR, now_ns))
            })
            .collect::<Vec<_>>();
        let rounds = handles
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(Option::is_some)
            .map(Option::unwrap)
            .collect::<Vec<_>>();

        //then
        assert_eq!(rounds.len(), 1);
        let round = rounds.get(0).unwrap();
        assert!(round.taken == THRESHOLD_FLOOR || round.taken == THRESHOLD_FLOOR + 1);
    }

    #[test]
    fn a_threshold_below_the_floor_uses_the_floor() {
        //given
        let trigger = Trigger::new(PERIOD_NS);

        //when
        let below = trigger.on_retire(THRESHOLD_FLOOR - 1, 5, now_ns);
        let reached = trigger.on_retire(1, 5, now_ns);

        //then
        assert!(below.is_none());
        assert!(reached.is_some());
    }

    #[test]
    fn the_count_dips_below_zero_then_recovers() {
        //given: a round took 1,000 counted objects but freed 1,001 (one `+1` not landed yet)
        let trigger = Trigger::new(PERIOD_NS);
        let round = trigger
            .on_retire(THRESHOLD_FLOOR, THRESHOLD_FLOOR, now_ns)
            .unwrap();

        //when
        trigger.end_round(round, THRESHOLD_FLOOR + 1);

        //then: −1, not a wrapped unsigned number; the late `+1` brings it back to 0
        assert_eq!(trigger.count.load(Ordering::Relaxed), -1);
        assert_eq!(trigger.owned_rounds(), 0);
        assert!(trigger.on_retire(1, THRESHOLD_FLOOR, now_ns).is_none());
        assert_eq!(trigger.count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_count_round_moves_the_due_time() {
        //given
        let trigger = Trigger::new(PERIOD_NS);

        //when
        trigger
            .on_retire(THRESHOLD_FLOOR, THRESHOLD_FLOOR, || 5)
            .unwrap();

        //then
        assert_eq!(trigger.due.load(Ordering::Relaxed), 5 + PERIOD_NS);
    }

    #[test]
    fn no_time_round_before_the_due_time() {
        //given
        let trigger = Trigger::new(PERIOD_NS);
        let due = trigger.due.load(Ordering::Relaxed);

        //when
        let round = trigger.on_retire(1, THRESHOLD_FLOOR, || due - 1);

        //then
        assert!(round.is_none());
    }

    #[test]
    fn a_time_round_at_the_due_time_takes_a_count_below_the_threshold() {
        //given: 9 waiting, far below the threshold
        let trigger = Trigger::new(PERIOD_NS);
        let due = trigger.due.load(Ordering::Relaxed);
        assert!(trigger.on_retire(9, THRESHOLD_FLOOR, || due - 1).is_none());

        //when: the 10th retire happens exactly at the due time (a round runs once now ≥ due)
        let round = trigger.on_retire(1, THRESHOLD_FLOOR, || due);

        //then
        let round = round.expect("due: a time round");
        assert_eq!(round.taken, 10);
        assert_eq!(trigger.count.load(Ordering::Relaxed), 0);
        assert_eq!(trigger.due.load(Ordering::Relaxed), due + PERIOD_NS);
    }

    #[test]
    fn a_time_round_runs_even_when_the_count_is_not_positive() {
        //given: −2, two late `+1`s still to land
        let trigger = Trigger::new(PERIOD_NS);
        let due = trigger.due.load(Ordering::Relaxed);
        trigger.count.store(-2, Ordering::Relaxed);

        //when: a retire past the due time owns the time round, but there is nothing to free
        let round = trigger.on_retire(1, THRESHOLD_FLOOR, || due + 1);

        //then
        assert!(round.is_some());
        let round = round.unwrap();
        assert_eq!(round.taken, -1);
        trigger.end_round(round, 0);
        assert_eq!(trigger.count.load(Ordering::Relaxed), -1);
    }

    #[test]
    fn take_now_always_returns_a_round() {
        //given
        let trigger = Trigger::new(PERIOD_NS);
        let due = trigger.due.load(Ordering::Relaxed);
        trigger.count.store(0, Ordering::Relaxed);

        //when
        let round = trigger.take_now(|| due + 1);
        //then
        assert_eq!(round.taken, 0);
        assert_eq!(trigger.owned_rounds.load(Ordering::Relaxed), 1);
        trigger.end_round(round, 0);
        assert_eq!(trigger.owned_rounds.load(Ordering::Relaxed), 0);
        assert_eq!(trigger.count.load(Ordering::Relaxed), 0);
        assert_eq!(trigger.due.load(Ordering::Relaxed), due + 1 + PERIOD_NS);
    }
}

#[cfg(all(test, loom))]
mod loom_test {
    use crate::clock::now_ns;
    use crate::sync::Ordering;
    use crate::trigger::{Trigger, PERIOD_NS, THRESHOLD_FLOOR};
    use loom::sync::Arc;

    #[test]
    fn two_threads_triggered_one_win() {
        loom::model(|| {
            //given
            let trigger = Arc::new(Trigger::new(PERIOD_NS));
            trigger.on_retire(THRESHOLD_FLOOR - 1, THRESHOLD_FLOOR, now_ns);

            //when
            let handles = (0..2)
                .map(|_| {
                    let t = trigger.clone();
                    loom::thread::spawn(move || t.on_retire(1, THRESHOLD_FLOOR, now_ns))
                })
                .collect::<Vec<_>>();
            let rounds = handles
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(Option::is_some)
                .map(Option::unwrap)
                .collect::<Vec<_>>();

            //then
            assert_eq!(rounds.len(), 1);
            let round = rounds.get(0).unwrap();
            assert_eq!(round.taken + trigger.count.load(Ordering::Relaxed), 1001);
        });
    }
}
