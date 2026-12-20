//! Shared quit confirmation for the tray, menu and keyboard shortcut.

use super::{AppState, Rc, adw, gio};
use gtk4::prelude::*;
use libadwaita::prelude::*;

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
        let dialog = adw::MessageDialog::builder()
            .transient_for(&window)
            .modal(true)
            .heading("Recording in progress")
            .body("Quitting now may interrupt a recording or leave an image unsaved.")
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
