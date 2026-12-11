//! Every setting of a scheme and the domain around it, in one place.

use std::time::Duration;

/// Every setting of a scheme and the domain around it.
///
/// Built once and given to the scheme (`FreeAll::new(config)`, later the hazard-pointer and
/// epoch schemes). The domain reads its own settings from the scheme
/// ([`Reclaimer::config`](crate::Reclaimer::config)), so they are never passed twice and
/// cannot disagree. [`ReclaimConfig::DEFAULT`] holds the tuned values.
///
/// How the round settings work together: an object is freed once `round_threshold` retired
/// objects are counted, or after at most `max_round_interval` — whichever comes first. But
/// rounds can only start when a thread adds its local count to the shared one, once every
/// `local_count_batch_size` retires; in offload mode the executor also checks the deadline
/// every `offload_check_interval`, so there the bound is `max_round_interval +
/// offload_check_interval`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReclaimConfig {
    /// Each thread counts its own retires locally and adds them to the shared count once
    /// every this many — so that one shared counter is not contended on every retire.
    /// A round can only start at one of these updates.
    pub local_count_batch_size: usize,

    /// A round starts once this many retired objects are counted. A scheme may raise it
    /// (hazard pointers: at least twice the number of records).
    pub round_threshold: usize,

    /// The longest time retired objects wait for a round: once this long has passed since
    /// the last round, the next check starts one, whatever the count.
    pub max_round_interval: Duration,

    /// How often the background thread of [`Domain::with_offload`](crate::Domain::with_offload)
    /// checks whether its domain's `max_round_interval` has passed. (`with_executor` uses the
    /// executor you pass, with its own timing.)
    pub offload_check_interval: Duration,

    /// Warning: this many retired objects not yet freed means rounds are not keeping up.
    /// Nothing is blocked.
    pub retired_objects_soft_limit: usize,

    /// Warning: more rounds than this waiting in the executor's queue means the executor is
    /// not keeping up. Nothing is blocked.
    pub executor_queue_soft_limit: usize,
}

impl ReclaimConfig {
    /// The tuned values.
    pub const DEFAULT: ReclaimConfig = ReclaimConfig {
        local_count_batch_size: 20,
        round_threshold: 1000,
        max_round_interval: Duration::from_secs(2),
        offload_check_interval: Duration::from_secs(1),
        retired_objects_soft_limit: 100_000,
        executor_queue_soft_limit: 10,
    };
}

impl Default for ReclaimConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}
