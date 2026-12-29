//! The spectrum keeps running through the ACARS airband lock (#1060).
//!
//! The lock moves the receiver to another rate and centre. Every frame is
//! stamped with the span and centre it was captured at, and the spectrum
//! shows only frames that match its own axis, so it has to be told both.
use super::{DspEventCtx, DspToUi, adw, handle_dsp_message, sidebar, test_support};
use sdr_core::acars_airband_lock::{ACARS_CENTER_HZ, ACARS_SOURCE_RATE_HZ};
use sdr_core::{SharedFftBuffer, fft_buffer::FftGeometry};

/// Where the user was listening before the lock: an R2 at its full rate.
const USER_CENTER_HZ: f64 = 100_000_000.0;
const USER_RATE_HZ: f64 = 10_000_000.0;
/// The user's rate after their frontend decimation of 32.
const USER_EFFECTIVE_RATE_HZ: f64 = 312_500.0;
const BINS: usize = 1024;

/// Offer the spectrum one frame stamped the way a local receiver stamps
/// it, and say whether the spectrum took it. A frame that was taken is the
/// one the frequency selection reads its axis from.
fn shows(ctx: &DspEventCtx, center_hz: f64, span_hz: f64) -> bool {
    let geometry = FftGeometry {
        source_id: ctx.state.source_id.get(),
        center_hz,
        span_hz,
        local_tuner: true,
        ..FftGeometry::default()
    };
    let frame = SharedFftBuffer::test_frame(&[-35.0; BINS], geometry);
    ctx.spectrum_handle
        .poll_receiver_frame(&frame, geometry.source_id);
    ctx.spectrum_handle.selection_axis(&ctx.state).is_some()
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn the_spectrum_shows_the_receiver_through_an_acars_engage_and_release() {
    adw::init().expect("GTK display");
    let (tune, _rx) = test_support::receiver();
    let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
    ctx.state.center_frequency.set(USER_CENTER_HZ);
    ctx.spectrum_handle.set_center_frequency(USER_CENTER_HZ);
    handle_dsp_message(DspToUi::DisplayBandwidth(USER_RATE_HZ), &ctx);
    assert!(shows(&ctx, USER_CENTER_HZ, USER_RATE_HZ));

    // What the controller sends for an engage, in its order.
    handle_dsp_message(DspToUi::SampleRateChanged(ACARS_SOURCE_RATE_HZ), &ctx);
    handle_dsp_message(DspToUi::DisplayBandwidth(ACARS_SOURCE_RATE_HZ), &ctx);
    handle_dsp_message(DspToUi::AcarsEnabledChanged(Ok(true)), &ctx);

    assert!(shows(&ctx, ACARS_CENTER_HZ, ACARS_SOURCE_RATE_HZ));

    // And for the release.
    handle_dsp_message(DspToUi::SampleRateChanged(USER_EFFECTIVE_RATE_HZ), &ctx);
    handle_dsp_message(DspToUi::DisplayBandwidth(USER_RATE_HZ), &ctx);
    handle_dsp_message(DspToUi::AcarsEnabledChanged(Ok(false)), &ctx);

    assert!(shows(&ctx, USER_CENTER_HZ, USER_RATE_HZ));
}

/// The frames of a receiver whose new span was never reported do not fit
/// the axis. This is why the controller must report it.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_lock_that_does_not_report_its_span_leaves_the_spectrum_without_frames() {
    adw::init().expect("GTK display");
    let (tune, _rx) = test_support::receiver();
    let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
    ctx.state.center_frequency.set(USER_CENTER_HZ);
    ctx.spectrum_handle.set_center_frequency(USER_CENTER_HZ);
    handle_dsp_message(DspToUi::DisplayBandwidth(USER_RATE_HZ), &ctx);

    handle_dsp_message(DspToUi::AcarsEnabledChanged(Ok(true)), &ctx);

    assert!(!shows(&ctx, ACARS_CENTER_HZ, ACARS_SOURCE_RATE_HZ));
}
