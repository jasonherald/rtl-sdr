//! The spectrum follows the engine's Invert IQ (#1070).
use super::{DspEventCtx, DspToUi, adw, handle_dsp_message, sidebar, test_support};
use sdr_core::{SharedFftBuffer, fft_buffer::FftGeometry};

const CENTER_HZ: f64 = 146_000_000.0;
const RATE_HZ: f64 = 2_500_000.0;

/// Offer the spectrum one frame of a local receiver, and say whether
/// "Select range" can mark a range on what the spectrum shows then.
fn selectable(ctx: &DspEventCtx, iq_inverted: bool) -> bool {
    let geometry = FftGeometry {
        source_id: ctx.state.source_id.get(),
        center_hz: CENTER_HZ,
        span_hz: RATE_HZ,
        local_tuner: true,
        iq_inverted,
        ..FftGeometry::default()
    };
    let frame = SharedFftBuffer::test_frame(&[-35.0; 1024], geometry);
    ctx.spectrum_handle
        .poll_receiver_frame(&frame, geometry.source_id);
    ctx.spectrum_handle.selection_axis(&ctx.state).is_some()
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn the_spectrum_takes_the_frames_of_the_inversion_it_was_told() {
    adw::init().expect("GTK display");
    let (tune, _rx) = test_support::receiver();
    let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
    ctx.state.center_frequency.set(CENTER_HZ);
    ctx.spectrum_handle.set_center_frequency(CENTER_HZ);
    handle_dsp_message(DspToUi::DisplayBandwidth(RATE_HZ), &ctx);
    assert!(selectable(&ctx, false));

    for inverted in [true, false] {
        handle_dsp_message(DspToUi::IqInversionApplied(inverted), &ctx);
        assert!(!selectable(&ctx, !inverted), "a frame from before");
        assert!(selectable(&ctx, inverted));
    }
}
