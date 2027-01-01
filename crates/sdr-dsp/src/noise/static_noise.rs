//! Tells an open gate that passes static from one that passes a call.

use std::time::Duration;

use sdr_types::Complex;

use super::envelope::{Envelope, WindowPool};
use super::quiet_level::OpenStretch;

/// Seconds, of one interval each. So long the gate passes static before that
/// is taken for the background. A fade of a call is shorter as a rule, and an
/// odd count has an interval in the middle.
const STATIC_SECONDS: usize = 3;

/// The time that is judged as a whole, or one block if that is longer. In a
/// shorter one the channel filter leaves so few independent samples that
/// noise has a steady envelope by chance now and then.
const JUDGED: Duration = Duration::from_millis(40);

/// The levels since the last carrier, for as long as the gate stays open.
pub(super) struct StaticStretch {
    pool: WindowPool,
    envelope: Envelope,
    /// How long `envelope` and the samples in `pool` last.
    judged: Duration,
    levels: OpenStretch<STATIC_SECONDS>,
}

impl StaticStretch {
    pub(super) fn new() -> Self {
        Self {
            pool: WindowPool::new(),
            envelope: Envelope::default(),
            judged: Duration::ZERO,
            levels: OpenStretch::new(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.pool.clear();
        self.envelope = Envelope::default();
        self.judged = Duration::ZERO;
        self.levels.clear();
    }

    pub(super) fn observe(&mut self, input: &[Complex], level_db: f32, duration: Duration) {
        self.levels.observe(level_db, duration);
        if let Some(window) = self.pool.read(input) {
            self.envelope.add(&window);
        }
        self.judged = self.judged.saturating_add(duration);
        if self.judged < JUDGED || self.envelope.is_empty() {
            return;
        }
        if self.envelope.has_carrier() {
            self.levels.clear();
        }
        self.envelope = Envelope::default();
        self.judged = Duration::ZERO;
    }

    /// The typical level of the static, once there has been nothing else for
    /// [`STATIC_SECONDS`]. Starts the count again. Waits for the end of a
    /// window that is not judged yet: a carrier can have started in it.
    pub(super) fn take_typical_db(&mut self) -> Option<f32> {
        if !self.judged.is_zero() {
            return None;
        }
        self.levels.take_typical_db(STATIC_SECONDS)
    }
}
