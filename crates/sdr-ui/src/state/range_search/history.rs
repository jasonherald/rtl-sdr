//! Session-local observations. Only confirmed call edges create results.
//! Cumulative progress can be overwritten or arrive after the final totals.
use crate::messages::{RangeEventKind as Event, RangeHit, RangeProgress, RangeTones};
use sdr_dsp::tone_detect::CtcssReading;
use sdr_scanner::range::sweep::{Target, Visit};
use sdr_types::DemodMode;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

pub(crate) const LIMIT: usize = 256;

/// Store the displayed channel, independently of the parked dial, hardware
/// center, current grid and any subsequently selected receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Station {
    pub frequency_hz: u64,
    pub mode: DemodMode,
    pub bandwidth_hz: u32,
}

impl From<&RangeHit> for Station {
    fn from(hit: &RangeHit) -> Self {
        Self {
            frequency_hz: hit.target.frequency_hz,
            mode: hit.mode,
            bandwidth_hz: hit.bandwidth_hz,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Summary {
    pub station: Station,
    pub calls: u64,
    pub first: SystemTime,
    pub last: SystemTime,
    pub active: Duration,
    pub peak_if_dbfs: Option<f32>,
    pub interrupted: bool,
    tones: RangeTones,
    // Receiver ordering remains stable across wall-clock adjustments.
    recent: (u64, u64, u64),
}

impl Summary {
    /// Do not suggest the previous transmission's tone on a fresh call.
    pub fn tone(self) -> CtcssReading {
        reading(self.tones)
    }
}

fn reading(tones: RangeTones) -> CtcssReading {
    if tones.observed == CtcssReading::Mixed {
        CtcssReading::Mixed
    } else {
        tones.latest
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Sort {
    #[default]
    Recent,
    Frequency,
    Calls,
}

struct Open {
    target: Target,
    start: u64,
    heard: SystemTime,
    credited: Duration,
    last_sample: u64,
    // The current transmission can outlive its discovery row after Clear.
    tones: RangeTones,
}

#[derive(Default)]
pub(crate) struct History {
    visit: Option<Visit>,
    rate: f64,
    // A per-visit high water mark also suppresses duplicates after Clear.
    latest_start: Option<u64>,
    open: Option<Open>,
    rows: BTreeMap<u64, Summary>,
    pub selected: Option<Station>,
    pub sort: Sort,
    pub incomplete: bool,
    pub evicted: bool,
    pub revision: u64,
}

impl History {
    pub fn session(&self) -> Option<u64> {
        self.visit.map(|visit| visit.session)
    }

    pub fn rows(&self) -> Vec<Summary> {
        let mut rows: Vec<_> = self.rows.values().copied().collect();
        match self.sort {
            Sort::Recent => rows.sort_by_key(|s| std::cmp::Reverse(s.recent)),
            Sort::Frequency => (), // BTreeMap already orders by displayed Hz.
            Sort::Calls => {
                rows.sort_by_key(|s| (std::cmp::Reverse(s.calls), s.station.frequency_hz));
            }
        }
        rows
    }

    pub fn selected_row(&self) -> Option<Summary> {
        self.summary(self.selected?)
    }

    pub fn summary(&self, station: Station) -> Option<Summary> {
        self.rows
            .get(&station.frequency_hz)
            .copied()
            .filter(|r| r.station == station)
    }

    pub fn tone_for(&self, target: Target) -> CtcssReading {
        self.open
            .as_ref()
            .filter(|call| call.target == target)
            .map_or(CtcssReading::Unknown, |call| {
                self.rows
                    .get(&target.frequency_hz)
                    .map_or_else(|| reading(call.tones), |row| row.tone())
            })
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.selected = None;
        self.incomplete = false;
        self.evicted = false;
        self.changed();
    }

    pub fn observe(&mut self, visit: Visit, kind: &Event, resumed_from: Option<u64>) {
        match kind {
            Event::Window {
                effective_rate_hz, ..
            } => self.window(visit, *effective_rate_hz, resumed_from),
            _ if self.visit != Some(visit) => (),
            Event::HitStarted(hit) if hit.target.visit == visit => self.start(hit),
            Event::HitEnded {
                target,
                active_samples,
                last_open_sample,
                peak_if_dbfs,
                tones,
                interrupted,
                end_sample,
            } if target.visit == visit => {
                let totals = RangeProgress {
                    target: *target,
                    active_samples: *active_samples,
                    last_open_sample: *last_open_sample,
                    peak_if_dbfs: *peak_if_dbfs,
                    tones: *tones,
                };
                self.end(totals, *end_sample, *interrupted);
            }
            _ => (),
        }
    }

    fn window(&mut self, visit: Visit, rate: f64, resumed_from: Option<u64>) {
        if let Some(old) = self.visit {
            if (visit.session, visit.serial) <= (old.session, old.serial) {
                return;
            }
            if visit.session != old.session && Some(old.session) != resumed_from {
                self.open = None;
                self.clear();
            } else {
                self.retire(false);
                if visit.session == old.session && visit.serial != old.serial.wrapping_add(1) {
                    self.incomplete = true;
                    self.changed();
                }
            }
        }
        if (self.visit.is_none_or(|v| v.session != visit.session) && visit.serial != 0)
            || !rate.is_finite()
            || rate <= 0.0
        {
            self.incomplete = true;
            self.changed();
        }
        self.visit = Some(visit);
        self.rate = rate;
        self.latest_start = None;
    }

    fn make_room(&mut self, hz: u64) {
        if self.rows.len() < LIMIT || self.rows.contains_key(&hz) {
            return;
        }
        if let Some(old) = self
            .rows
            .values()
            .min_by_key(|s| s.recent)
            .map(|s| s.station)
        {
            self.rows.remove(&old.frequency_hz);
            if self.selected == Some(old) {
                self.selected = None;
            }
            self.evicted = true;
        }
    }

    fn start(&mut self, hit: &RangeHit) {
        let target = hit.target;
        if self
            .latest_start
            .is_some_and(|last| target.first_end_sample <= last)
        {
            return;
        }
        self.retire(false);
        self.latest_start = Some(target.first_end_sample);
        let station = Station::from(hit);
        // This timestamp is recorded by the receiver even with no ASR worker.
        let heard = hit.transcript.switched_at;
        self.make_room(station.frequency_hz);
        let row = self.rows.entry(station.frequency_hz).or_insert(Summary {
            station,
            first: heard,
            last: heard,
            calls: 0,
            active: Duration::ZERO,
            peak_if_dbfs: None,
            tones: RangeTones::default(),
            interrupted: false,
            recent: (0, 0, 0),
        });
        row.tones.latest = CtcssReading::Unknown;
        row.calls = row.calls.saturating_add(1);
        row.last = heard;
        row.recent = (
            target.visit.session,
            target.visit.serial,
            target.first_end_sample,
        );
        self.open = Some(Open {
            target,
            start: hit.start_sample,
            heard,
            credited: Duration::ZERO,
            last_sample: hit.start_sample,
            tones: RangeTones::default(),
        });
        self.changed();
    }

    /// Convert the cumulative sample count once per update. Taking a delta
    /// of rounded totals avoids per-block rounding error and double credit.
    pub fn progress(&mut self, totals: RangeProgress) {
        let Some(call) = self.open.as_mut().filter(|c| c.target == totals.target) else {
            return;
        };
        if totals.last_open_sample < call.last_sample {
            return;
        }
        let Some(elapsed) = totals.last_open_sample.checked_sub(call.start) else {
            return;
        };
        let Some(active) = duration(totals.active_samples, self.rate) else {
            return;
        };
        if active < call.credited || totals.active_samples > elapsed {
            return;
        }
        let Some(last) = duration(elapsed, self.rate).and_then(|d| call.heard.checked_add(d))
        else {
            return;
        };
        let delta = active.saturating_sub(call.credited);
        call.credited = active;
        call.last_sample = totals.last_open_sample;
        call.tones.latest = totals.tones.latest;
        call.tones.observed = call.tones.observed.combine(totals.tones.observed);
        // Keep tracking validated progress without recreating a cleared row.
        let Some(row) = self.rows.get_mut(&call.target.frequency_hz) else {
            return;
        };
        row.active = row.active.saturating_add(delta);
        row.tones.latest = totals.tones.latest;
        row.tones.observed = row.tones.observed.combine(totals.tones.observed);
        row.last = last;
        if let Some(peak) = totals.peak_if_dbfs.filter(|p| p.is_finite()) {
            row.peak_if_dbfs = Some(row.peak_if_dbfs.map_or(peak, |prior| prior.max(peak)));
        }
        self.changed();
    }

    fn end(&mut self, totals: RangeProgress, end: u64, interrupted: bool) {
        if self.open.as_ref().is_none_or(|c| c.target != totals.target) {
            if self
                .latest_start
                .is_none_or(|last| totals.target.first_end_sample > last)
            {
                self.incomplete = true;
                self.changed();
            }
            return;
        }
        if end >= totals.last_open_sample {
            self.progress(totals);
        }
        let complete = end >= totals.last_open_sample
            && self.open.as_ref().is_some_and(|c| {
                c.last_sample == totals.last_open_sample
                    && Some(c.credited) == duration(totals.active_samples, self.rate)
            });
        if complete && !interrupted {
            self.open = None;
        } else {
            self.retire(complete);
        }
    }

    fn retire(&mut self, totals_received: bool) {
        if let Some(call) = self.open.take()
            && let Some(row) = self.rows.get_mut(&call.target.frequency_hz)
        {
            row.interrupted = true;
            self.incomplete |= !totals_received;
            self.changed();
        }
    }

    pub fn finish(&mut self, session: u64, lost: bool) {
        if self.visit.is_some_and(|v| v.session == session) {
            self.retire(false);
            if lost {
                self.incomplete = true;
                self.changed();
            }
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "IQ sample counts below 2^53 are exact even for multi-year calls at typical rates"
)]
fn duration(samples: u64, rate: f64) -> Option<Duration> {
    if !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    Duration::try_from_secs_f64(samples as f64 / rate).ok()
}

#[cfg(test)]
mod tests;
