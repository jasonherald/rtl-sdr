//! Build a complete plan against the live source before touching hardware.
use super::{DspState, SourceType, audio};
use sdr_scanner::cluster::{ClusterConfig, ClusterLimits, ClusterRotation, ClusterSquelch};
use std::ops::RangeInclusive;

fn profile(state: &DspState, priority_interruption: bool) -> ClusterConfig {
    let radio = &state.radio;
    let gate = radio.if_chain();
    let squelch = if gate.auto_squelch_enabled() {
        ClusterSquelch::Auto
    } else if gate.squelch_enabled() {
        ClusterSquelch::Manual(gate.squelch_level())
    } else {
        ClusterSquelch::Disabled
    };
    ClusterConfig {
        squelch,
        device_voice: radio.voice_squelch_mode(),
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
fn same_display_center(current: f64, requested: u64) -> bool {
    const MAX_EXACT_HZ: u64 = 1 << f64::MANTISSA_DIGITS;
    requested <= MAX_EXACT_HZ && current.to_bits() == (requested as f64).to_bits()
}

pub(super) fn check_source(
    state: &DspState,
    source_id: crate::messages::SourceSelectionId,
    center_hz: u64,
) -> Result<(), String> {
    if !state.running || state.source_id != source_id {
        return Err("Cluster scan needs the current live receiver".into());
    }
    let source = state.source.as_ref().ok_or("Receiver unavailable")?;
    match state.source_type {
        SourceType::Airspy => {}
        SourceType::RtlSdr if source.read_segment().is_some() => {}
        _ => return Err("No verified IQ boundary. Use sequential scanning on this source.".into()),
    }
    let rate = source.sample_rate();
    if !rate.is_finite()
        || rate.to_bits() != state.sample_rate.to_bits()
        || state.frontend.sample_rate().to_bits() != state.sample_rate.to_bits()
    {
        return Err("Receiver sample rate is unverified".into());
    }
    if !same_display_center(state.center_freq, center_hz) {
        return Err("Receiver center changed".into());
    }
    check_ownership(state)
}

fn check_ownership(state: &DspState) -> Result<(), String> {
    if state.scanner_active()
        || state.acars_pre_lock.is_some()
        || state.orbcomm_enabled
        || state.wefax_handoff.is_some()
        || state.wefax_image.is_some()
        || state.sstv_image.is_some()
        || state.lrpt_image.is_some()
        || audio::recording_active(state)
        || state.audio_tap_tx.is_some()
    {
        return Err("Receiver, recording or audio tap already in use".into());
    }
    if state.radio.if_chain().fm_if_nr_enabled() {
        return Err("Cluster scan cannot use FM IF noise reduction yet (#1120)".into());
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
    let rate = state.frontend.effective_sample_rate();
    let limits = ClusterLimits {
        capture_rate_hz: state.sample_rate.floor() as u32,
        edge_guard_hz,
        vfo_span_hz: rate.floor() as u32,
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
