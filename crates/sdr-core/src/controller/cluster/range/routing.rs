//! Emit one ordered call lifetime. Silence in hang retains ownership but
//! contributes neither active time nor power to the final hit.
use super::{DspState, Event, SearchWindow, Visit, transcription};
use crate::messages::{
    RangeEvent, RangeHit, RangeOutput, RangeProgress, RangeTones, SourceSelectionId,
};
use sdr_dsp::tone_detect::{CtcssIdentifier, CtcssReading};
use sdr_scanner::{
    ChannelKey,
    cluster::ClusterBlock,
    range::sweep::{Status, Target},
};
use sdr_types::DemodMode;

const PROGRESS_UPDATES_PER_SECOND: f64 = 4.0;

struct Call {
    target: Target,
    active: u64,
    peak_power: f32,
    last_open: u64,
    next_update: u64,
    tones: RangeTones,
}

impl Call {
    fn observe_tones(&mut self, detector: &mut CtcssIdentifier, start: u64, audio: &[f32]) -> bool {
        let before = self.tones;
        // A reply within the hang shares the target, never the tone run.
        if self.last_open != start {
            self.tones.latest = CtcssReading::Unknown;
        }
        let reading = detector.observe(audio);
        self.tones.latest = self.tones.latest.combine(reading);
        self.tones.observed = self.tones.observed.combine(reading);
        self.tones != before
    }

    fn peak(&self) -> Option<f32> {
        (self.peak_power > 0.0).then(|| 10.0 * self.peak_power.log10())
    }

    fn totals(&self) -> RangeProgress {
        RangeProgress {
            target: self.target,
            active_samples: self.active,
            last_open_sample: self.last_open,
            peak_if_dbfs: self.peak(),
            tones: self.tones,
        }
    }
}

pub(super) struct Output {
    id: SourceSelectionId,
    events: RangeOutput,
    bandwidth_hz: u32,
    last: Option<Status>,
    call: Option<Call>,
    end_sample: u64,
    update_interval: u64,
    identifier: CtcssIdentifier,
}

impl Output {
    pub(super) fn new(id: SourceSelectionId, events: RangeOutput, bandwidth_hz: u32) -> Self {
        Self {
            id,
            events,
            bandwidth_hz,
            last: None,
            call: None,
            end_sample: 0,
            update_interval: 0,
            identifier: CtcssIdentifier::default(),
        }
    }

    pub(super) fn check(&self) -> Result<(), &'static str> {
        self.events
            .connected()
            .then_some(())
            .ok_or("Range Search subscriber disconnected")
    }

    /// The call in progress, with its totals so far.
    pub(super) fn call(&self) -> Option<RangeProgress> {
        self.call.as_ref().map(Call::totals)
    }

    pub(super) fn send(&self, visit: Visit, kind: Event) -> Result<(), &'static str> {
        self.events.send(RangeEvent {
            source_id: self.id,
            visit,
            kind,
        })
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "verified post-decimation sample rate in Hz"
    )]
    pub(super) fn window(
        &mut self,
        visit: Visit,
        window: &SearchWindow,
        total: usize,
        effective_rate_hz: f64,
    ) -> Result<(), &'static str> {
        self.last = None;
        self.end_sample = 0;
        self.update_interval = (effective_rate_hz / PROGRESS_UPDATES_PER_SECOND).ceil() as u64;
        let frequencies = window.channels_hz();
        self.send(
            visit,
            Event::Window {
                center_hz: window.center_hz,
                tuner_hz: window.tuner_hz,
                total,
                first_hz: frequencies[0],
                last_hz: frequencies[frequencies.len() - 1],
                effective_rate_hz,
            },
        )
    }

    pub(super) fn status(&mut self, status: Status) -> Result<(), &'static str> {
        if self.last != Some(status) {
            self.send(status.visit, Event::Status(status))?;
            self.last = Some(status);
        }
        Ok(())
    }

    fn start(&mut self, state: &mut DspState, target: Target) -> Result<(), &'static str> {
        let key = ChannelKey {
            name: format!("Range {} Hz", target.frequency_hz),
            frequency_hz: target.frequency_hz,
        };
        transcription::set_owner(state, Some(&key));
        let transcript = state
            .transcription
            .owner
            .clone()
            .ok_or("Missing Range Search owner")?;
        self.send(
            target.visit,
            Event::HitStarted(RangeHit {
                target,
                transcript,
                mode: DemodMode::Nfm,
                bandwidth_hz: self.bandwidth_hz,
                start_sample: self.end_sample,
            }),
        )?;
        self.call = Some(Call {
            target,
            active: 0,
            peak_power: 0.0,
            last_open: self.end_sample,
            next_update: 0,
            tones: RangeTones::default(),
        });
        Ok(())
    }

    pub(super) fn end(
        &mut self,
        state: &mut DspState,
        interrupted: bool,
    ) -> Result<(), &'static str> {
        transcription::set_owner(state, None);
        if let Some(call) = self.call.take() {
            self.identifier.reset();
            self.send(
                call.target.visit,
                Event::HitEnded {
                    target: call.target,
                    end_sample: self.end_sample,
                    active_samples: call.active,
                    peak_if_dbfs: call.peak(),
                    tones: call.tones,
                    last_open_sample: call.last_open,
                    interrupted,
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn route(
        &mut self,
        state: &mut DspState,
        status: Status,
        block: &ClusterBlock<'_>,
    ) -> Result<(), &'static str> {
        if status.owner() != self.call.as_ref().map(|c| c.target) {
            self.end(state, false)?;
            if let Some(target) = status.owner() {
                self.start(state, target)?;
            }
        }
        self.status(status)?;
        let audible = block.audible.is_some() && block.audible == block.selection.owner;
        if audible {
            let call = self.call.as_mut().ok_or("Unowned Range Search audio")?;
            let changed =
                call.observe_tones(&mut self.identifier, self.end_sample, block.tone_audio);
            call.active += block.end_sample - self.end_sample;
            call.peak_power = call.peak_power.max(block.if_power.unwrap_or_default());
            call.last_open = block.end_sample;
            if changed || block.end_sample >= call.next_update {
                self.events.progress(call.totals());
                call.next_update = block.end_sample.saturating_add(self.update_interval);
            }
        } else if let Some(call) = &self.call
            && call.last_open == self.end_sample
            && call.active > 0
        {
            self.identifier.reset();
            // Flush a short burst when entering hang. Silence adds nothing.
            self.events.progress(call.totals());
        }
        self.end_sample = block.end_sample;
        transcription::send_cluster(state, audible, block.audio);
        state.bufs.audio.extend_from_slice(block.audio);
        Ok(())
    }
}
