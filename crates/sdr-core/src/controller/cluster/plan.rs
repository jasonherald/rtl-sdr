//! Build a complete plan against the live source before touching hardware.
use super::{ClusterSpeech, ClusterWindowRequest, DspState, SourceType, StopReason, audio};
use crate::controller::scanner::quiet_levels::has_agc;
use sdr_scanner::cluster::{
    AutoStart, ClusterConfig, ClusterLimits, ClusterRotation, ClusterSquelch,
};
use std::ops::RangeInclusive;

pub(super) fn profile(state: &DspState, priority_interruption: bool) -> ClusterConfig {
    let radio = &state.radio;
    let squelch = if radio.auto_squelch_preference() {
        // Any change of the gain or of another setting that scales the signal
        // ends the scan, and the levels with it.
        ClusterSquelch::Auto(if has_agc(state) {
            AutoStart::Settle
        } else {
            AutoStart::Remember
        })
    } else if radio.squelch_preference() {
        ClusterSquelch::Manual(radio.if_chain().squelch_level())
    } else {
        ClusterSquelch::Disabled
    };
    ClusterConfig {
        squelch,
        device_voice: radio.voice_squelch_preference(),
        ctcss_threshold: radio.ctcss_threshold(),
        software_agc: radio.software_agc_preference(),
        high_pass: radio.high_pass_preference(),
        deemphasis: radio.deemphasis_mode(),
        notch_hz: radio
            .af_chain()
            .notch_enabled()
            .then(|| radio.af_chain().notch_frequency()),
        priority_interruption,
    }
}

// The source applies the converter offset before validating the device's
// u32 range. Here both sides refer to exact integer Hz on the display axis.
#[allow(clippy::cast_precision_loss, reason = "bounded to exact f64 integers")]
pub(super) fn same_display_center(current: f64, requested: u64) -> bool {
    const MAX_EXACT_HZ: u64 = 1 << f64::MANTISSA_DIGITS;
    requested <= MAX_EXACT_HZ && current.to_bits() == (requested as f64).to_bits()
}

#[derive(Debug, thiserror::Error)]
pub(super) enum StartError {
    #[error("Cluster scan needs the current live receiver")]
    WrongSource,
    #[error("Receiver unavailable")]
    Missing,
    #[error("No verified IQ boundary. Use sequential scanning on this source.")]
    Unverified,
    #[error("Receiver sample rate is unverified")]
    Rate,
    #[error("Receiver center changed")]
    Moved,
    #[error("Receiver or audio tap already in use")]
    Busy,
    #[error("Cluster scan cannot use FM IF noise reduction yet (#1120)")]
    NoiseReduction,
    #[error("No supported cluster range for this converter")]
    Converter,
    #[error("Scanner panel closed")]
    PanelClosed,
    #[error("Recording already in use")]
    Recording,
    #[error("Transcription tap already in use")]
    Transcription,
    #[error("Cluster snapshot contains a locked-out bookmark")]
    LockedOut,
}

impl StartError {
    /// The `reason` of a log line.
    pub(super) fn name(&self) -> StopReason {
        match self {
            Self::WrongSource => "source_changed",
            Self::Missing => "no_receiver",
            Self::Unverified => "source_unverified",
            Self::Rate => "rate_unverified",
            Self::Moved => "center_changed",
            Self::Busy => "receiver_busy",
            Self::NoiseReduction => "noise_reduction",
            Self::Converter => "converter",
            Self::PanelClosed => super::log::CLIENT_GONE,
            Self::Recording => "recording",
            Self::Transcription => "transcription",
            Self::LockedOut => "locked_out",
        }
    }
}

/// Engine clients have their own speech feed. The bookmark panel alone
/// can reuse a live transcription tap and hand off manual recordings.
pub(super) fn check_engine(
    state: &DspState,
    request: &ClusterWindowRequest,
) -> Result<(), StartError> {
    check_source(state, request.source_id, request.center_hz)?;
    if audio::recording_active(state) {
        return Err(StartError::Recording);
    }
    if state.transcription.tx.is_some() {
        return Err(StartError::Transcription);
    }
    if request
        .channels
        .iter()
        .any(|ch| state.scan.scanner.is_locked_out(&ch.key))
    {
        return Err(StartError::LockedOut);
    }
    Ok(())
}

pub(super) fn prepare_engine(
    state: &DspState,
    request: &ClusterWindowRequest,
    range: Option<RangeInclusive<u64>>,
) -> Result<ClusterRotation, String> {
    let rotation = prepare(
        state,
        request.channels.clone(),
        request.center_hz,
        request.edge_guard_hz,
        request.priority_interruption,
        range,
    )?;
    if request.speech.is_some() && rotation.max_audio_frames() > ClusterSpeech::MAX_FRAMES {
        return Err("Cluster interval exceeds speech packet capacity".into());
    }
    Ok(rotation)
}

pub(super) fn check_source(
    state: &DspState,
    source_id: crate::messages::SourceSelectionId,
    center_hz: u64,
) -> Result<(), StartError> {
    if !state.running || state.source_id != source_id {
        return Err(StartError::WrongSource);
    }
    let source = state.source.as_ref().ok_or(StartError::Missing)?;
    match state.source_type {
        SourceType::Airspy => {}
        SourceType::RtlSdr if source.read_segment().is_some() => {}
        _ => return Err(StartError::Unverified),
    }
    let rate = source.sample_rate();
    if !rate.is_finite()
        || rate.to_bits() != state.sample_rate.to_bits()
        || state.frontend.sample_rate().to_bits() != state.sample_rate.to_bits()
    {
        return Err(StartError::Rate);
    }
    if !same_display_center(state.center_freq, center_hz) {
        return Err(StartError::Moved);
    }
    check_ownership(state)
}

fn check_ownership(state: &DspState) -> Result<(), StartError> {
    if state.scanner_active()
        || state.acars.pre_lock.is_some()
        || state.orbcomm.enabled
        || state.wefax.handoff.is_some()
        || state.wefax.image.is_some()
        || state.sstv.image.is_some()
        || state.lrpt.image.is_some()
        || state.audio_tap.tx.is_some()
    {
        return Err(StartError::Busy);
    }
    if state.radio.if_chain().fm_if_nr_enabled() {
        return Err(StartError::NoiseReduction);
    }
    Ok(())
}

// The caller supplies the tuner-specific limits. Also check every planned
// center against the local adapters' integer-Hz converter arithmetic.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn legal_centers(
    offset: f64,
    requested: RangeInclusive<u64>,
) -> Result<RangeInclusive<u64>, String> {
    const MAX_EXACT: u64 = 1 << f64::MANTISSA_DIGITS;
    if !offset.is_finite() || offset.fract() != 0.0 || offset > f64::from(u32::MAX) {
        return Err("Invalid cluster converter offset".into());
    }
    let min = (*requested.start()).max((-offset).max(0.0) as u64);
    let max = (*requested.end())
        .min(MAX_EXACT)
        .min((f64::from(u32::MAX) - offset) as u64);
    if min > max {
        return Err("No legal cluster center after converter correction".into());
    }
    Ok(min..=max)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn prepare(
    state: &DspState,
    channels: Vec<sdr_scanner::ScannerChannel>,
    center_hz: u64,
    edge_guard_hz: u32,
    priority_interruption: bool,
    range: Option<RangeInclusive<u64>>,
) -> Result<ClusterRotation, String> {
    let centers = match range {
        Some(range) => legal_centers(state.converter_offset_hz, range)?,
        None => center_hz..=center_hz,
    };
    // Not the front end's rate, which has the decimation of the manual mode.
    // The scan works without one (see `full_rate`).
    let rate = state.sample_rate;
    let capture_rate_hz = rate.floor() as u32;
    let limits = ClusterLimits {
        capture_rate_hz,
        edge_guard_hz,
        vfo_span_hz: capture_rate_hz,
        min_center_hz: *centers.start(),
        max_center_hz: *centers.end(),
    };
    let rotation = ClusterRotation::new(
        channels,
        limits,
        center_hz,
        rate,
        profile(state, priority_interruption),
    )
    .map_err(|e| e.to_string())?;
    Ok(rotation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdr_types::DemodMode;

    /// Differs from the default level.
    const USER_LEVEL_DB: f32 = -42.0;

    #[test]
    fn a_cluster_plan_made_in_a_mode_without_squelch_carries_the_users_squelch() {
        for (manual, auto, expected) in [
            (true, false, ClusterSquelch::Manual(USER_LEVEL_DB)),
            (false, true, ClusterSquelch::Auto(AutoStart::Remember)),
            (true, true, ClusterSquelch::Auto(AutoStart::Remember)),
            (false, false, ClusterSquelch::Disabled),
        ] {
            let (tx, _rx) = std::sync::mpsc::channel();
            let mut state = DspState::new(tx).expect("state");
            state.radio.set_squelch(USER_LEVEL_DB);
            state.radio.set_squelch_enabled(manual);
            state.radio.set_auto_squelch_enabled(auto);
            state.radio.set_mode(DemodMode::Cw).expect("CW");
            assert_eq!(profile(&state, false).squelch, expected);
        }
    }

    /// The paths are other channels than the one with the override.
    #[test]
    fn a_plan_made_while_a_channel_overrides_the_voice_squelch_goes_by_the_users() {
        use sdr_dsp::voice_squelch::VoiceSquelchMode::{Off, Snr, Syllabic};
        let users = Snr { threshold_db: 9.0 };
        for channel in [Off, Syllabic { threshold: 0.15 }] {
            let (tx, _rx) = std::sync::mpsc::channel();
            let mut state = DspState::new(tx).expect("state");
            state.radio.set_mode(DemodMode::Nfm).expect("NFM");
            state.radio.set_voice_squelch_mode(users).expect("valid");
            let over = state.radio.set_voice_squelch_override(Some(channel));
            over.expect("valid");
            assert_eq!(state.radio.voice_squelch_mode(), channel);
            assert_eq!(profile(&state, false).device_voice, users);
        }
    }
}
