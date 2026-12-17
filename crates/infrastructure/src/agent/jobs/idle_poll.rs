use std::time::{Duration, Instant};

const ACTIVE_DELAY: Duration = Duration::from_millis(250);
const MAX_IDLE_DELAY: Duration = Duration::from_secs(1);
pub(super) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3);

/// Back off only when a deterministic tick found no work. Heartbeats and
/// subscription polling retain independent deadlines, including zero delay
/// when the next deadline became due during the current catalog reads.
pub(super) struct IdlePoll(Duration);

impl Default for IdlePoll {
    fn default() -> Self {
        Self(ACTIVE_DELAY)
    }
}

impl IdlePoll {
    pub(super) fn worked(&mut self) {
        self.0 = ACTIVE_DELAY;
    }

    pub(super) fn delay(
        &mut self,
        now: Instant,
        heartbeat_due: Instant,
        schedule_due: Option<Instant>,
    ) -> Duration {
        let deadline = schedule_due.map_or(heartbeat_due, |due| due.min(heartbeat_due));
        let delay = self.0.min(deadline.saturating_duration_since(now));
        self.0 = self.0.saturating_mul(2).min(MAX_IDLE_DELAY);
        delay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_ticks_back_off_but_never_miss_control_deadlines() {
        let now = Instant::now();
        let hb = now + HEARTBEAT_INTERVAL;
        let mut polling = IdlePoll::default();
        for ms in [250, 500, 1000, 1000] {
            assert_eq!(polling.delay(now, hb, None), Duration::from_millis(ms));
        }
        let scheduled = now + Duration::from_millis(90);
        assert_eq!(
            polling.delay(now, hb, Some(scheduled)),
            Duration::from_millis(90)
        );
        assert_eq!(polling.delay(hb, hb, None), Duration::ZERO);
        polling.worked();
        assert_eq!(polling.delay(now, hb, None), ACTIVE_DELAY);
    }
}
