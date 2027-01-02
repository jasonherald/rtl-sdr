//! Sample-clocked window visits. Hardware confirmation and settling belong
//! to the controller. A change of bookmark within a visit never tunes.
use super::{
    ClusterBlock, ClusterConfig, ClusterLimits, ClusterPlanError, ClusterReceiver, ClusterSquelch,
    ReceiveError, ScanCluster, geometry, plan_clusters, split,
};
use crate::{PRIORITY_CHECK_INTERVAL, Pick, ScannerChannel};
use sdr_types::Complex;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum RotationError {
    #[error(transparent)]
    Plan(#[from] ClusterPlanError),
    #[error("Cluster scan needs at least one unlocked bookmark")]
    Empty,
    #[error(transparent)]
    Receive(#[from] ReceiveError),
}

// Keep the ordinary cursor independent of extra priority visits. Never
// revisit the window we just left or the one due immediately after a sweep.
struct Schedule {
    current: usize,
    next: usize,
    count: usize,
    regular: u32,
    priority: Vec<usize>,
    sweep: usize,
    /// For the log: how `current` was chosen.
    pick: Pick,
}

impl Schedule {
    fn new(windows: &[ScanCluster], channels: &[ScannerChannel]) -> Self {
        let mut priority: Vec<_> = windows
            .iter()
            .enumerate()
            .filter(|(_, w)| w.channel_indices.iter().any(|&i| channels[i].priority > 0))
            .map(|(i, _)| i)
            .collect();
        if priority.len() == windows.len() {
            priority.clear();
        }
        Self {
            current: 0,
            next: 1 % windows.len(),
            count: windows.len(),
            regular: 1,
            priority,
            sweep: 0,
            pick: Pick::NewRotation,
        }
    }

    fn advance(&mut self) {
        if self.regular >= PRIORITY_CHECK_INTERVAL {
            // The regular cursor stays parked throughout the sweep, even
            // when several priority windows have already been visited.
            let previous = self.next.checked_sub(1).unwrap_or(self.count - 1);
            while let Some(&index) = self.priority.get(self.sweep) {
                self.sweep += 1;
                if index != previous && index != self.next {
                    self.current = index;
                    self.pick = Pick::PriorityCheck;
                    return;
                }
            }
            self.sweep = 0;
            self.regular = 0;
        }
        self.current = self.next;
        self.pick = if self.current == 0 {
            Pick::NewRotation
        } else {
            Pick::SameRotation
        };
        self.next = (self.next + 1) % self.count;
        self.regular += 1;
    }
}

/// One immutable bookmark snapshot. Prepare every window before the first
/// tune, but retain only one set of FFT buffers between visits.
pub struct ClusterRotation {
    channels: Arc<[ScannerChannel]>,
    windows: Vec<ScanCluster>,
    span_hz: u32,
    schedule: Schedule,
    rate: f64,
    config: ClusterConfig,
    receiver: ClusterReceiver,
    max_frames: usize,
}

impl ClusterRotation {
    /// The preferred center is the current display frequency. Keep it if
    /// usable, particularly for a single window. Fixed bounds pin a visit.
    /// A window in which the detector finds too little free spectrum is cut
    /// in two.
    pub fn new(
        channels: Vec<ScannerChannel>,
        limits: ClusterLimits,
        preferred: u64,
        rate: f64,
        config: ClusterConfig,
    ) -> Result<Self, RotationError> {
        let span_hz = geometry::usable_span(limits)?;
        let mut pending = plan_clusters(&channels, limits)?;
        pending.reverse();
        let channels: Arc<[_]> = channels.into();
        let mut windows = Vec::with_capacity(pending.len());
        let mut first = None;
        let mut max_frames = 0;
        while let Some(mut window) = pending.pop() {
            window.center_hz = choose_center(&window, &channels, preferred);
            let center_hz = window.center_hz;
            let snapshot = Arc::clone(&channels);
            match ClusterReceiver::from_snapshot(snapshot, &window, center_hz, rate, config) {
                Ok(receiver) => {
                    max_frames = max_frames.max(receiver.max_audio_frames());
                    first.get_or_insert(receiver);
                    windows.push(window);
                }
                // Each cut leaves fewer channels in a window, so this ends.
                Err(error) => match split::split(&window, &channels, limits, &error) {
                    Some([lower, upper]) => pending.extend([upper, lower]),
                    None => return Err(error.into()),
                },
            }
        }
        Ok(Self {
            receiver: first.ok_or(RotationError::Empty)?,
            schedule: Schedule::new(&windows, &channels),
            channels,
            windows,
            span_hz,
            rate,
            config,
            max_frames,
        })
    }

    /// Index in the center-ordered plan, total windows and required RF center.
    #[must_use]
    pub fn visit(&self) -> (usize, usize, u64) {
        let i = self.schedule.current;
        (i, self.windows.len(), self.windows[i].center_hz)
    }

    /// How the scan came to the window of this visit.
    #[must_use]
    pub fn pick(&self) -> Pick {
        self.schedule.pick
    }

    /// How many channels the window of this visit has.
    #[must_use]
    pub fn watched(&self) -> usize {
        self.windows[self.schedule.current].channel_indices.len()
    }

    /// How many channels all windows have.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.channels.len()
    }

    /// The widest that a window of this plan can be, in Hz.
    #[must_use]
    pub fn span_hz(&self) -> u32 {
        self.span_hz
    }

    #[must_use]
    pub fn squelch(&self) -> ClusterSquelch {
        self.config.squelch
    }

    #[must_use]
    pub fn max_audio_frames(&self) -> usize {
        self.max_frames
    }

    /// Stereo frames to reserve for one read, including delayed audio
    /// from earlier reads. Each speech packet still covers one interval.
    #[must_use]
    pub fn max_frames_per_read(&self, pairs: usize) -> usize {
        self.max_frames
            .saturating_mul(ClusterReceiver::max_intervals(self.rate, pairs))
    }

    /// Feed only confirmed, settled IQ. On `true`, discard the remainder
    /// of this read and confirm the new visit before feeding more samples.
    /// On error, abandon the rotation.
    pub fn push(
        &mut self,
        iq: &[Complex],
        mut emit: impl FnMut(ClusterBlock<'_>),
    ) -> Result<bool, ReceiveError> {
        let multiple = self.windows.len() > 1;
        let advance = self.receiver.push_until(iq, |block| {
            let done = multiple && block.selection.advance;
            emit(block);
            done
        })?;
        if advance {
            self.schedule.advance();
            let next = &self.windows[self.schedule.current];
            self.receiver = ClusterReceiver::from_snapshot(
                Arc::clone(&self.channels),
                next,
                next.center_hz,
                self.rate,
                self.config,
            )?;
        }
        Ok(advance)
    }
}

// A constant component at zero offset is removed by the detector. Prefer
// centers outside the watched passbands when there is room to do so.
// Exact fits still use the planner's valid midpoint.
fn choose_center(window: &ScanCluster, channels: &[ScannerChannel], preferred: u64) -> u64 {
    let low = *window.center_range_hz.start();
    let high = *window.center_range_hz.end();
    let mid = window.center_hz;
    [
        preferred,
        mid,
        u64::midpoint(low, mid),
        u64::midpoint(mid, high),
        low,
        high,
    ]
    .into_iter()
    .find(|&center| {
        window.center_range_hz.contains(&center)
            && window.channel_indices.iter().all(|&i| {
                let channel = &channels[i];
                let delta = center.abs_diff(channel.frequency_hz());
                u32::try_from(delta).is_ok_and(|hz| 2.0 * f64::from(hz) > channel.bandwidth)
            })
    })
    .unwrap_or(mid)
}
