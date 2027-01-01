//! A channel of the window with its rules, and the times that they give.

use super::SelectionError;
use crate::{
    ScannerChannel,
    scanner::{CTCSS_PROBE_MS, VOICE_PROBE_MS},
};
use sdr_dsp::tone_detect::ctcss_tone_index;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::{DemodMode, NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

pub(super) struct Member {
    pub(super) index: usize,
    pub(super) priority: bool,
    pub(super) hang: u64,
    pub(super) budget: u64,
    pub(super) reply_budget: u64,
    pub(super) ctcss: CtcssMode,
    pub(super) voice: VoiceSquelchMode,
    // One attempt per idle rotation. A rejected carrier also has to
    // drop out of the detector before it can consume another probe.
    pub(super) attempted: bool,
    pub(super) rejected: bool,
    /// For the log.
    pub(super) call: Call,
}

/// Whether the log knows of a call on the channel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Call {
    None,
    /// It was heard, and its end is not told yet.
    Heard,
}

impl Member {
    pub(super) fn new(
        index: usize,
        channel: &ScannerChannel,
        rate: f64,
        warmup_budget: u64,
        device_voice: VoiceSquelchMode,
    ) -> Result<Self, SelectionError> {
        let ctcss = channel.ctcss.unwrap_or(CtcssMode::Off);
        let voice = channel.voice_squelch.unwrap_or(device_voice);
        if channel.demod_mode != DemodMode::Nfm
            || matches!(ctcss, CtcssMode::Tone(hz) if ctcss_tone_index(hz).is_none())
            || voice.validate().is_err()
            || !(NFM_MIN_BANDWIDTH..=NFM_MAX_BANDWIDTH).contains(&channel.bandwidth)
            || channel.bandwidth > rate
        {
            return Err(SelectionError::InvalidChannel { index });
        }
        // A tone needs consecutive full windows and may start in a partial one.
        let budget = match ctcss {
            CtcssMode::Off => warmup_budget,
            CtcssMode::Tone(_) => warmup_budget.max(samples(rate, f64::from(CTCSS_PROBE_MS))),
        };
        // A reply uses the settled path. Voice and CTCSS integrate in
        // parallel, so a combined check shares one tone deadline.
        let reply_budget = match ctcss {
            CtcssMode::Tone(_) => budget,
            CtcssMode::Off if voice.is_active() => samples(rate, f64::from(VOICE_PROBE_MS)),
            CtcssMode::Off => 0,
        };
        Ok(Self {
            index,
            priority: channel.priority > 0,
            hang: samples(rate, f64::from(channel.hang_ms)),
            budget,
            reply_budget,
            ctcss,
            voice,
            attempted: false,
            rejected: false,
            call: Call::None,
        })
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn samples(rate: f64, ms: f64) -> u64 {
    (rate * ms / 1_000.0).ceil() as u64
}
