//! Exercise APT through the actual auto-recorder action interpreter.
#![allow(clippy::unwrap_used)]

use super::*;
use crate::pass_log::tests::{arm, read};
use sidebar::satellites_recorder::{Action, PassOutput};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const NORAD_ID: u32 = 33_591;
const DOWNLINK_HZ: u64 = 137_100_000;
const BANDWIDTH_HZ: u32 = 38_000;
const SAVE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(1);

fn recorder_without_parent() -> RecorderDeps {
    let (tx, _) = mpsc::channel();
    let config = Arc::new(sdr_config::ConfigManager::in_memory(&serde_json::json!({})));
    let state = AppState::new_shared(tx, Arc::clone(&config));
    let parent_provider = {
        let state = Rc::clone(&state);
        Rc::new(move || {
            assert!(
                state.apt_recording.in_progress(),
                "record before opening the viewer"
            );
            state.apt_recording.push_line(&sdr_dsp::apt::AptLine {
                sync_quality: 1.0,
                ..Default::default()
            });
            None
        })
    };
    RecorderDeps {
        state,
        config,
        parent_provider,
        tune: Rc::new(|freq, mode, bandwidth| {
            assert_eq!(
                (freq, mode, bandwidth),
                (DOWNLINK_HZ, sdr_types::DemodMode::Nfm, BANDWIDTH_HZ)
            );
        }),
        set_playing: Rc::new(|playing| assert!(playing)),
        cache: None,
        toast_overlay: glib::WeakRef::new(),
        scanner_switch: gtk4::Switch::new(),
        radio: sidebar::build_radio_panel(),
        doppler_switch: adw::SwitchRow::new(),
        auto_record_composites_switch: adw::SwitchRow::new(),
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_apt_pass_exports_when_viewer_has_no_parent() {
    adw::init().unwrap();
    let deps = recorder_without_parent();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pass.png");
    arm(&deps.state.pass_log, PassOutput::AptPng(path.clone()), None);
    interpret_recorder_action(
        &deps,
        Action::StartAutoRecord {
            satellite: "NOAA 19".into(),
            norad_id: NORAD_ID,
            freq_hz: DOWNLINK_HZ,
            mode: sdr_types::DemodMode::Nfm,
            bandwidth_hz: BANDWIDTH_HZ,
            protocol: sdr_sat::ImagingProtocol::Apt,
        },
    );
    assert!(deps.state.apt_viewer.borrow().is_none());
    interpret_recorder_action(&deps, Action::SavePng(path.clone()));
    let deadline = Instant::now() + SAVE_TIMEOUT;
    let context = glib::MainContext::ref_thread_default();
    while deps.state.is_recording() {
        assert!(
            Instant::now() < deadline,
            "APT worker did not finish successfully"
        );
        if !context.iteration(false) {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
    let mut file = std::fs::File::open(path).unwrap();
    let image = gtk4::cairo::ImageSurface::create_from_png(&mut file).unwrap();
    assert_eq!(image.height(), 1);
    let text = read(&deps.state.pass_log, dir.path(), 1);
    assert!(text.contains("APT — armed, 1 line decoded, 1 PNG saved"));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_pass_log_distinguishes_empty_apt_from_failed_png() {
    adw::init().unwrap();
    let deps = recorder_without_parent();
    let state = &deps.state;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("existing.png");
    std::fs::write(&path, b"keep").unwrap();
    for has_line in [false, true] {
        arm(&state.pass_log, PassOutput::AptPng(path.clone()), None);
        state.apt_recording.start(false);
        if has_line {
            state
                .apt_recording
                .push_line(&sdr_dsp::apt::AptLine::default());
        }
        interpret_recorder_action(&deps, Action::SavePng(path.clone()));
        let text = read(&state.pass_log, tmp.path(), 1 + usize::from(has_line));
        assert!(text.contains("APT — armed, 0 lines decoded, no PNGs saved"));
        assert_eq!(text.contains("1 line decoded, PNG save failed"), has_line);
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"keep");
}
