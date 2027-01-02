//! When an attempt must end, and how the fence and the broker stay ahead of that moment.

use crate::fence::COMMAND_LIMIT;
use std::time::{Duration, Instant, SystemTime};

/// Whatever the approved limits say.
const LONGEST_RUNTIME: Duration = Duration::from_secs(15);
/// How long before the deadline the broker stops the worker. Half of it is left to read the
/// fence counters while the entry certainly exists.
const STOPS_EARLY: Duration = Duration::from_secs(1);
/// Adding the entry may take this long, and its timeout only starts then.
const ENTRY_ENDS_EARLY: Duration = COMMAND_LIMIT;

/// Set once, before the start is requested. Nothing extends it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline {
    ends: Instant,
    policy_ends: SystemTime,
}

impl Deadline {
    /// The earlier of the approved runtime and the end of the policy.
    pub(crate) fn new(
        now: Instant,
        wall: SystemTime,
        runtime: Duration,
        policy_ends: SystemTime,
    ) -> Self {
        // An error means that the policy ended before now.
        let policy_left = policy_ends.duration_since(wall).unwrap_or_default();
        Self {
            ends: now + runtime.min(LONGEST_RUNTIME).min(policy_left),
            policy_ends,
        }
    }

    /// The time until the broker stops the worker.
    pub(crate) fn time_left(&self, now: Instant) -> Duration {
        self.ends.saturating_duration_since(now + STOPS_EARLY)
    }

    /// Timers stand still while a virtual machine is paused, so this is asked separately.
    pub(crate) fn policy_has_ended(&self, wall: SystemTime) -> bool {
        wall >= self.policy_ends
    }

    /// How long the fence entry may last. `None` if the worker must not start any more.
    pub(crate) fn entry_lasts(&self, now: Instant, wall: SystemTime) -> Option<Duration> {
        if self.policy_has_ended(wall) || self.time_left(now).is_zero() {
            return None;
        }
        Some(self.ends.saturating_duration_since(now + ENTRY_ENDS_EARLY))
    }

    /// Whether the fence entry still existed at `read`. Later, repeated packets of the
    /// approved connection are counted as suspicious.
    pub(crate) fn entry_existed(&self, read: Instant) -> bool {
        read + ENTRY_ENDS_EARLY < self.ends
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// The time until the broker stops, for a runtime and a policy that ends in `policy`.
    fn left(runtime: Duration, policy: Duration) -> Duration {
        let (now, wall) = (Instant::now(), SystemTime::now());
        Deadline::new(now, wall, runtime, wall + policy).time_left(now)
    }

    #[test]
    fn the_deadline_is_the_earlier_limit() {
        assert_eq!(left(5 * SECOND, 60 * SECOND), 4 * SECOND);
        assert_eq!(left(10 * SECOND, 3 * SECOND), 2 * SECOND);
        assert_eq!(left(60 * SECOND, 60 * SECOND), 14 * SECOND);
    }

    #[test]
    fn an_ended_policy_leaves_no_time() {
        assert_eq!(left(10 * SECOND, Duration::ZERO), Duration::ZERO);
        let (now, wall) = (Instant::now(), SystemTime::now());
        let ended = Deadline::new(now, wall, 10 * SECOND, wall - SECOND);
        assert_eq!(ended.time_left(now), Duration::ZERO);

        // The wall clock moved on, but the monotonic one did not.
        let deadline = Deadline::new(now, wall, 10 * SECOND, wall + 60 * SECOND);
        assert!(!deadline.policy_has_ended(wall));
        assert!(deadline.policy_has_ended(wall + 60 * SECOND));
        assert_eq!(deadline.entry_lasts(now, wall + 60 * SECOND), None);
        assert!(deadline.entry_lasts(now, wall).is_some());
    }

    #[test]
    fn the_entry_ends_before_the_deadline() {
        let (now, wall) = (Instant::now(), SystemTime::now());
        let deadline = Deadline::new(now, wall, 10 * SECOND, wall + 60 * SECOND);
        let lasts = deadline.entry_lasts(now, wall).expect("time is left");
        assert!(lasts + COMMAND_LIMIT <= 10 * SECOND);
        // Added at once, it still exists when the broker stops and reads the counters.
        assert!(lasts >= deadline.time_left(now) + COMMAND_LIMIT);
        // Without time for the worker there is no entry.
        assert_eq!(deadline.entry_lasts(now + 9 * SECOND, wall), None);
    }

    #[test]
    fn a_late_counter_reading_is_not_used() {
        let (now, wall) = (Instant::now(), SystemTime::now());
        let deadline = Deadline::new(now, wall, 10 * SECOND, wall + 60 * SECOND);
        let lasts = deadline.entry_lasts(now, wall).expect("time is left");
        assert!(deadline.entry_existed(now + lasts - Duration::from_millis(1)));
        assert!(!deadline.entry_existed(now + lasts));
    }
}
