use super::*;
use crate::controller::source::Ended;
mod airspy_rx;
mod transcript_ownership;

fn rate_request(id: u64, rate_hz: f64) -> UiToDsp {
    UiToDsp::SetSampleRate {
        id: crate::messages::RateEditId(id),
        rate_hz,
    }
}

fn select_source(id: u64, source_type: SourceType) -> UiToDsp {
    UiToDsp::SetSourceType {
        id: crate::messages::SourceSelectionId(id),
        source_type,
    }
}

fn tune_request(freq_hz: f64) -> UiToDsp {
    UiToDsp::Tune { id: 42, freq_hz }
}

fn assert_tune_reply(events: &[DspToUi], expected: Result<(), crate::messages::TuneRejection>) {
    let mut replies = events.iter().filter(|event| {
        matches!(
            event,
            DspToUi::TuneResult { .. } | DspToUi::VfoOffsetChanged(_)
        )
    });
    assert!(
        matches!(replies.next(), Some(DspToUi::TuneResult { id: 42, result }) if *result == expected),
        "missing or unexpected tune result: {events:?}"
    );
    let offset = expected.as_ref().err().map_or(0.0, |held| held.vfo_hz);
    assert!(
        matches!(replies.next(), Some(DspToUi::VfoOffsetChanged(hz)) if hz.to_bits() == offset.to_bits()),
        "{events:?}"
    );
    assert!(replies.next().is_none(), "duplicate tune reply: {events:?}");
}

/// Compile-time validation that DSP buffer constants are consistent.
const _: () = {
    assert!(DEFAULT_FFT_SIZE > 0);
    assert!(DEFAULT_SAMPLE_RATE > 0.0);
    assert!(DEFAULT_CENTER_FREQ > 0.0);
    assert!(RECV_TIMEOUT_MS > 0);
    assert!(VFO_OUTPUT_PADDING > 0);
};

/// Drain every pending `DspToUi` event from `rx`.
fn drain(rx: &mpsc::Receiver<DspToUi>) -> Vec<DspToUi> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

/// The last `(effective rate, spectrum span)` the UI was told in `events`,
/// or `None` when either report is missing. The UI has no other way to learn
/// them, and drops every spectrum frame whose span differs from the last one
/// reported (#1060).
fn last_report(events: &[DspToUi]) -> Option<(f64, f64)> {
    let rate = events.iter().rev().find_map(|event| match event {
        DspToUi::SampleRateChanged(hz) => Some(*hz),
        _ => None,
    })?;
    let span = events.iter().rev().find_map(|event| match event {
        DspToUi::DisplayBandwidth(hz) => Some(*hz),
        _ => None,
    })?;
    Some((rate, span))
}

/// Every effective rate the UI was told in `events`, in order. The status
/// bar shows the last one (#1064).
fn rates_reported(events: &[DspToUi]) -> Vec<f64> {
    events
        .iter()
        .filter_map(|event| match event {
            DspToUi::SampleRateChanged(hz) => Some(*hz),
            _ => None,
        })
        .collect()
}

fn test_pre_lock_snapshot() -> crate::acars_airband_lock::PreLockSnapshot {
    crate::acars_airband_lock::PreLockSnapshot {
        source_rate_hz: 2_400_000.0,
        center_freq_hz: 100_000_000.0,
        vfo_offset_hz: 0.0,
        source_type: SourceType::RtlSdr,
        frontend_decim: 8,
    }
}

// ACARS decode-tap unit tests (#474). Inlined here per the
// workspace convention (tests at file bottom in
// `#[cfg(test)] mod tests`); access `acars_decode_tap`
// directly through the module hierarchy. End-to-end
// engage→ack→disengage is covered by the `Engine`-API
// integration test in `tests/acars_pipeline_integration.rs`.

use crate::acars_airband_lock::{ACARS_CENTER_HZ, ACARS_SOURCE_RATE_HZ, US_SIX_CHANNELS_HZ};

mod cluster;
mod command_handlers;
mod decoder_locks;
mod diag_lines;
mod frontend_vfo;
mod health_lines;
mod lifecycle;
mod lrpt;
mod orbcomm;
mod rates;
mod recording_acars;
mod rtl_sdr_gaps;
mod rtl_tcp_loss;
mod setting_failures;
mod source_lines;
mod sstv;
mod wefax;
mod wefax_reconnect;
