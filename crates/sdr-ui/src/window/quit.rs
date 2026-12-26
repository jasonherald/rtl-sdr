//! Shared quit confirmation for the tray, menu and keyboard shortcut.

use super::{AppState, Rc, adw, gio};
use gtk4::prelude::*;
use libadwaita::prelude::*;

/// Wait for the final GPIO/stop attempts before releasing the application.
/// GTK cannot rely on another polling tick once a quit has been confirmed.
pub(super) fn shutdown_and_flush(
    engine: &sdr_core::Engine,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
) -> Option<String> {
    persist_shutdown(engine.shutdown_report(), config)
}

fn persist_shutdown(
    result: Result<crate::messages::ShutdownReport, sdr_core::EngineError>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
) -> Option<String> {
    let mut warnings = match result {
        Ok(report) => {
            if let Some(gain) = report.airspy_gain {
                crate::sidebar::source_panel::save_airspy_gain(config, gain);
            }
            if let Some(hz) = report.airspy_rate_hz {
                crate::sidebar::source_panel::save_airspy_rate_hz(config, hz);
            }
            crate::sidebar::source_panel::save_bias_preferences(config, &report.preferences);
            report.release_failures.into_iter().collect::<Vec<_>>()
        }
        Err(error) => vec![format!("Receiver shutdown unconfirmed. {error}")],
    };
    if let Err(error) = config.flush() {
        warnings.push(format!(
            "Could not save the latest receiver settings, including Bias-T. {error}"
        ));
    }
    if warnings.is_empty() {
        return None;
    }
    let message = warnings.join("\n");
    tracing::error!(%message, "shutdown warning");
    Some(message)
}

/// Quit may come from a hidden tray window. Keep the parent alive until
/// the operator sees any release failures recorded during this session.
pub(super) fn warn_before_close(window: &impl IsA<gtk4::Window>, message: &str) {
    let window = window.as_ref().clone();
    window.present();
    let dialog = adw::MessageDialog::builder()
        .transient_for(&window)
        .modal(true)
        .heading("Check the receiver before reconnecting equipment")
        .body(message)
        .build();
    dialog.add_response("quit", "_Close");
    dialog.set_close_response("quit");
    dialog.connect_response(None, move |dlg, _| {
        dlg.destroy();
        window.destroy();
    });
    dialog.present();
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
        if state.quitting.get() { return; }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_enabled(
        events: &std::sync::mpsc::Receiver<crate::messages::DspToUi>,
    ) -> crate::messages::BiasTeeStatus {
        use crate::messages::DspToUi;
        loop {
            let msg = events
                .recv_timeout(std::time::Duration::from_secs(3))
                .expect("status");
            if let DspToUi::BiasTeeStatus(status) = msg
                && status.enabled == Some(true)
            {
                break status;
            }
        }
    }

    #[test]
    fn airspy_quit_persists_only_accepted_edits_without_a_gtk_poll() {
        use crate::messages::{GainEdit, GainEditId, SourceType, UiToDsp};
        use sdr_config::ConfigManager;
        use std::sync::Arc;

        let (_dir, path) = crate::test_util::test_output_path("quit-rate.json");
        let defaults = serde_json::json!({});
        let config = Arc::new(ConfigManager::load(&path, &defaults).expect("config"));
        let engine = sdr_core::Engine::new(path.clone()).expect("DSP");
        let sender = engine.command_sender();
        sender
            .send(UiToDsp::SetSourceType {
                source_type: SourceType::Airspy,
                id: crate::messages::SourceSelectionId(1),
            })
            .expect("source");
        sender
            .send(UiToDsp::SetSampleRate {
                id: crate::messages::RateEditId(1),
                rate_hz: 6_000_000.0,
            })
            .expect("edit");
        sender
            .send(UiToDsp::SetSampleRate {
                id: crate::messages::RateEditId(2),
                rate_hz: f64::NAN,
            })
            .expect("invalid edit");
        for (id, step) in [(1, 0), (2, 22)] {
            sender
                .send(UiToDsp::SetAirspyGain {
                    id: GainEditId(id),
                    edit: GainEdit::Step(step),
                })
                .expect("edit gain");
        }
        assert!(shutdown_and_flush(&engine, &config).is_none());
        let reopened = ConfigManager::load(&path, &defaults).expect("reload");
        assert_eq!(
            crate::sidebar::source_panel::load_airspy_gain(&reopened).step,
            0
        );
        assert_eq!(
            crate::sidebar::source_panel::load_airspy_rate_hz(&reopened),
            6_000_000
        );
    }

    #[test]
    fn real_quit_saves_queued_off_even_if_gtk_never_reads_the_update() {
        use crate::messages::{AirspyUnit, BiasPreferences, SourceType, UiToDsp};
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
            .send(UiToDsp::SetSourceType {
                source_type: SourceType::Airspy,
                id: crate::messages::SourceSelectionId(1),
            })
            .expect("source");
        sender
            .send(UiToDsp::SetAirspyUnit(AirspyUnit::Serial(42)))
            .expect("unit");
        sender
            .send(UiToDsp::RestoreBiasPreferences(prefs.clone()))
            .expect("restore");
        let receiver = wait_for_enabled(&events);
        // Invalidate the displayed generation before the OFF reaches the DSP.
        sender
            .send(UiToDsp::SetAirspyUnit(AirspyUnit::Serial(43)))
            .expect("switch");
        sender
            .send(UiToDsp::SetBiasTee {
                receiver,
                enabled: false,
            })
            .expect("OFF");
        // Keep the command sender alive and deliberately do not drain the event.
        assert!(shutdown_and_flush(&engine, &config).is_none());
        let reopened = Arc::new(ConfigManager::load(&path, &defaults).expect("reload"));
        prefs.airspy.remove(&42);
        assert_eq!(load_bias_preferences(&reopened), prefs);
    }

    #[gtk4::test]
    #[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
    fn release_warning_keeps_the_window_until_ack_and_saves_final_preferences() {
        use crate::sidebar::source_panel::load_bias_preferences;
        use sdr_config::ConfigManager;
        use std::sync::Arc;
        adw::init().expect("initialize GTK");
        let (_dir, path) = crate::test_util::test_output_path("quit-warning.json");
        let defaults = serde_json::json!({});
        let config = Arc::new(ConfigManager::load(&path, &defaults).expect("load quit settings"));
        let mut report = crate::messages::ShutdownReport::default();
        report.preferences.airspy.insert(43);
        let failure = "Airspy 000000000000002A shutdown failed. Bias-T OFF unconfirmed.";
        report.release_failures.insert(failure.into());
        let warning = persist_shutdown(Ok(report), &config).expect("warning");
        let reopened = Arc::new(ConfigManager::load(&path, &defaults).expect("load quit settings"));
        assert_eq!(load_bias_preferences(&reopened).airspy, [43].into());
        let parent = gtk4::Window::new();
        warn_before_close(&parent, &warning);
        let dialog = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
            .find(|d| d.transient_for().as_ref() == Some(&parent))
            .expect("warning visible before closing");
        assert!(parent.is_visible());
        assert_eq!(dialog.body(), failure);
        dialog.response("quit");
        assert!(!parent.is_visible());
    }
}
