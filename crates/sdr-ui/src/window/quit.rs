//! Shared quit confirmation for the tray, menu and keyboard shortcut.

use super::{AppState, Rc, adw, gio};
use gtk4::prelude::*;
use libadwaita::prelude::*;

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
