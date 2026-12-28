//! Emit one ordered call lifetime. Silence in hang retains ownership but
//! contributes neither active time nor power to the final hit.
use super::{DspState, Event, SearchWindow, Visit, transcription};
use crate::messages::{RangeEvent, RangeHit, RangeOutput, SourceSelectionId};
use sdr_scanner::{
    ChannelKey,
    cluster::ClusterBlock,
    range::sweep::{Status, Target},
};
use sdr_types::DemodMode;

struct Call {
    target: Target,
    active: u64,
    peak_power: f32,
}

pub(super) struct Output {
    id: SourceSelectionId,
    events: RangeOutput,
    bandwidth_hz: u32,
    last: Option<Status>,
    call: Option<Call>,
    end_sample: u64,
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
        }
    }

    pub(super) fn check(&self) -> Result<(), &'static str> {
        self.events
            .connected()
            .then_some(())
            .ok_or("Range Search subscriber disconnected")
    }

    pub(super) fn send(&self, visit: Visit, kind: Event) -> Result<(), &'static str> {
        self.events.send(RangeEvent {
            source_id: self.id,
            visit,
            kind,
        })
    }

    pub(super) fn window(
        &mut self,
        visit: Visit,
        window: &SearchWindow,
        total: usize,
        effective_rate_hz: f64,
    ) -> Result<(), &'static str> {
        self.last = None;
        self.end_sample = 0;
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
            .transcript_owner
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
        });
        Ok(())
    }

    pub(super) fn end(&mut self, state: &mut DspState) -> Result<(), &'static str> {
        transcription::set_owner(state, None);
        if let Some(call) = self.call.take() {
            self.send(
                call.target.visit,
                Event::HitEnded {
                    target: call.target,
                    end_sample: self.end_sample,
                    active_samples: call.active,
                    peak_if_dbfs: (call.peak_power > 0.0).then(|| 10.0 * call.peak_power.log10()),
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
            self.end(state)?;
            if let Some(target) = status.owner() {
                self.start(state, target)?;
            }
        }
        self.status(status)?;
        let audible = block.audible.is_some() && block.audible == block.selection.owner;
        if audible {
            let call = self.call.as_mut().ok_or("Unowned Range Search audio")?;
            call.active += block.end_sample - self.end_sample;
            call.peak_power = call.peak_power.max(block.if_power.unwrap_or_default());
        }
        self.end_sample = block.end_sample;
        transcription::send_cluster(state, audible, block.audio);
        state.audio_buf.extend_from_slice(block.audio);
        Ok(())
    }
}
