//! Shared quit confirmation for the tray, menu and keyboard shortcut.

use super::{AppState, Rc, adw, gio};
use gtk4::prelude::*;
use libadwaita::prelude::*;

/// Wait for the final GPIO/stop attempts before releasing the application.
/// GTK cannot rely on another polling tick once a quit has been confirmed.
pub(super) fn shutdown_and_flush(
    engine: &sdr_core::Engine,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
) {
    match engine.shutdown_with_preferences() {
        Ok(prefs) => crate::sidebar::source_panel::save_bias_preferences(config, &prefs),
        Err(error) => tracing::error!(%error, "receiver shutdown unconfirmed"),
    }
    if let Err(error) = config.flush() {
        tracing::warn!(%error, "config flush at quit failed");
    }
}

/// Use the same confirmation for an actual main-window close as for Quit.
/// The confirmed action destroys the window directly.
pub(super) fn confirm_image_close(state: &AppState, actions: &impl IsA<gio::ActionGroup>) -> bool {
    if !state.apt_recording.in_progress()
        && !state.lrpt_saves.in_progress()
        && state.lrpt_recording_pass.borrow().is_none()
    {
        return false;
    }
    actions.activate_action("tray-quit", None);
    true
}

pub(super) fn tray_quit_action(
    state: &Rc<AppState>,
    window: &impl IsA<gtk4::Window>,
    quit: impl Fn() + 'static,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new("tray-quit", None);
    let state = Rc::clone(state);
    let window = window.as_ref().clone();
    let quit = Rc::new(quit);
    action.connect_activate(move |_, _| {
        if !state.is_recording() {
            quit();
            return;
        }
        let body = if state.lrpt_saves.has_failed() {
            "Quitting will discard unsaved images and may interrupt a recording. Use Retry PNG in the LRPT viewer and check the APT viewer for other unsaved passes.".to_owned()
        } else if state.apt_recording.has_failed() {
            format!("Quitting will discard unsaved APT images and may interrupt a recording. The recorder keeps up to {} failed passes. Use Retry PNG in the APT viewer before quitting.", crate::apt_viewer::MAX_FAILED_EXPORTS)
        } else {
            "Quitting now may interrupt a recording or leave an image unsaved.".to_owned()
        };
        let dialog = adw::MessageDialog::builder()
            .transient_for(&window)
            .modal(true)
            .heading("Recording in progress")
            .body(body)
            .build();
        dialog.add_response("cancel", "_Cancel");
        dialog.add_response("quit", "_Quit anyway");
        dialog.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let confirm = Rc::clone(&quit);
        dialog.connect_response(None, move |dlg, response| {
            if response == "quit" {
                confirm();
            }
            dlg.close();
        });
        dialog.present();
    });
    action
}

#[test]
fn real_quit_saves_queued_off_even_if_gtk_never_reads_the_update() {
    use crate::messages::{AirspyUnit, BiasPreferences, DspToUi, SourceType, UiToDsp};
    use crate::sidebar::source_panel::{load_bias_preferences, save_bias_preferences};
    use sdr_config::ConfigManager;
    use std::sync::Arc;

    let (_dir, path) = crate::test_util::test_output_path("quit.json");
    let defaults = serde_json::json!({});
    let config = Arc::new(ConfigManager::load(&path, &defaults).expect("config"));
    let mut prefs = BiasPreferences {
        airspy: [42, 43].into(),
        rtl: ["A".into()].into(),
    };
    save_bias_preferences(&config, &prefs);
    config.flush().expect("initial ON");
    let engine = sdr_core::Engine::new(path.clone()).expect("DSP");
    let events = engine.subscribe().expect("GTK receiver");
    let sender = engine.command_sender();
    sender
        .send(UiToDsp::SetSourceType(SourceType::Airspy))
        .expect("source");
    sender
        .send(UiToDsp::SetAirspyUnit(AirspyUnit::Serial(42)))
        .expect("unit");
    sender
        .send(UiToDsp::RestoreBiasPreferences(prefs.clone()))
        .expect("restore");
    let generation = loop {
        let msg = events
            .recv_timeout(std::time::Duration::from_secs(3))
            .expect("status");
        if let DspToUi::BiasTeeStatus(status) = msg
            && status.enabled == Some(true)
        {
            break status.generation;
        }
    };
    sender
        .send(UiToDsp::SetBiasTee {
            generation,
            enabled: false,
        })
        .expect("OFF");
    // Keep the command sender alive and deliberately do not drain the event.
    shutdown_and_flush(&engine, &config);
    let reopened = Arc::new(ConfigManager::load(&path, &defaults).expect("reload"));
    prefs.airspy.remove(&42);
    assert_eq!(load_bias_preferences(&reopened), prefs);
}
