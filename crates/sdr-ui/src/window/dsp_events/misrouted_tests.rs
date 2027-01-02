//! An event at the wrong place is logged by its kind alone (#1239).
use super::{DspEventCtx, DspToUi, adw, on_device_capability_event, sidebar, test_support};
use sdr_types::log_capture::capture;

const CHANNEL: &str = "Made up";
const FREQ_HZ: u64 = 146_520_000;
const BANDWIDTH_HZ: f64 = 12_500.0;

fn channel_event() -> DspToUi {
    DspToUi::ScannerActiveChannelChanged {
        key: None,
        freq_hz: FREQ_HZ,
        demod_mode: sdr_types::DemodMode::Nfm,
        bandwidth: BANDWIDTH_HZ,
        name: CHANNEL.to_owned(),
        ctcss: None,
        voice_squelch: None,
    }
}

fn assert_kind_alone(route: impl FnOnce(DspToUi)) {
    let ((), lines) = capture("warn", || route(channel_event()));
    assert_eq!(lines.len(), 1, "{lines:?}");
    let kind = lines[0].field("event");
    assert_eq!(kind, Some("ScannerActiveChannelChanged"), "{lines:?}");
    assert!(!format!("{lines:?}").contains(CHANNEL), "{lines:?}");
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn an_event_at_the_wrong_place_is_logged_without_its_content() {
    adw::init().expect("GTK display");
    let (tune, _rx) = test_support::receiver();
    let ctx: DspEventCtx = test_support::dispatcher(tune, &sidebar::build_panels());
    assert_kind_alone(|event| on_device_capability_event(&ctx, event));
    assert_kind_alone(|event| {
        crate::window::source::rates::handle_event(&ctx.state, &ctx.sample_rate_row, event);
    });
}
