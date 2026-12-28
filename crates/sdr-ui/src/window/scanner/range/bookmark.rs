//! A pending bookmark belongs to one confirmed RF station. The receiver
//! and the highlighted history row can both change while the dialog is open.
use super::{Ui, mhz};
use crate::sidebar::{
    BookmarksPanel, SidebarPanels,
    navigation_panel::{Bookmark, demod_mode_to_string},
};
use crate::state::range_search::history::Station;
use crate::viewer::plain_toast;
use gtk4::glib;
use libadwaita::{self as adw, prelude::*};
use sdr_dsp::tone_detect::{CtcssReading, CtcssTone};
use sdr_radio::af_chain::CtcssMode;
use std::rc::{Rc, Weak};

pub(super) struct Destination {
    panel: Weak<BookmarksPanel>,
    name_entry: glib::WeakRef<adw::EntryRow>,
    overlay: glib::WeakRef<adw::ToastOverlay>,
    dialog: glib::WeakRef<adw::Dialog>,
}

impl Destination {
    pub(super) fn new(panels: &SidebarPanels, overlay: &adw::ToastOverlay) -> Self {
        Self {
            panel: Rc::downgrade(&panels.bookmarks),
            name_entry: panels.navigation.name_entry.downgrade(),
            overlay: overlay.downgrade(),
            dialog: glib::WeakRef::new(),
        }
    }
}

struct Form {
    name: adw::EntryRow,
    tone: Option<(adw::SwitchRow, CtcssTone)>,
    matches: gtk4::Label,
    error: gtk4::Label,
}

fn dialog_content(dialog: &adw::Dialog) -> gtk4::Box {
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&content));
    dialog.set_child(Some(&toolbar));
    content
}

fn tone_choice(
    group: &adw::PreferencesGroup,
    reading: CtcssReading,
) -> Option<(adw::SwitchRow, CtcssTone)> {
    let CtcssReading::Tone(tone) = reading else {
        return None;
    };
    let switch = adw::SwitchRow::builder()
        .title(format!("Require {:.1} Hz CTCSS", tone.hz()))
        .subtitle("When recalled, only play calls with this tone.")
        .active(false)
        .build();
    group.add(&switch);
    Some((switch, tone))
}

impl Form {
    fn build(
        dialog: &adw::Dialog,
        station: Station,
        reading: CtcssReading,
    ) -> (Self, gtk4::Button) {
        let frequency = format!("{} MHz", mhz(station.frequency_hz));
        let group = adw::PreferencesGroup::builder()
            .title(&frequency)
            .description(format!(
                "{} · {:.3} kHz filter",
                demod_mode_to_string(station.mode),
                f64::from(station.bandwidth_hz) / 1000.0
            ))
            .build();
        let name = adw::EntryRow::builder()
            .title("Name")
            .text(&frequency)
            .build();
        group.add(&name);
        let tone = tone_choice(&group, reading);
        let message = || {
            gtk4::Label::builder()
                .wrap(true)
                .xalign(0.0)
                .visible(false)
                .build()
        };
        let matches = message();
        let error = message();
        error.add_css_class("error");
        let save = gtk4::Button::builder()
            .label("Save")
            .css_classes(["suggested-action"])
            .build();
        let content = dialog_content(dialog);
        content.append(&group);
        content.append(&matches);
        content.append(&error);
        content.append(&save);
        (
            Self {
                name,
                tone,
                matches,
                error,
            },
            save,
        )
    }

    fn candidate(
        &self,
        station: Station,
        existing: &[Bookmark],
        save: &gtk4::Button,
    ) -> Option<Bookmark> {
        let name = self.name.text();
        let name = name.trim();
        let mut matches = existing
            .iter()
            .filter(|b| b.frequency == station.frequency_hz)
            .peekable();
        if !self.matches.is_visible() && matches.peek().is_some() {
            self.show_matches(existing, station.frequency_hz, save);
            return None;
        }
        if name.is_empty() || matches.any(|b| b.name.trim().eq_ignore_ascii_case(name)) {
            self.error.set_text("Choose a different bookmark name.");
            self.error.set_visible(true);
            return None;
        }
        let mut candidate = Bookmark::new(
            name,
            station.frequency_hz,
            station.mode,
            f64::from(station.bandwidth_hz),
        );
        // Direct recall intentionally inherits absent legacy preferences.
        // A new NFM discovery should never inherit a previous tone gate.
        if station.mode == sdr_types::DemodMode::Nfm {
            candidate.ctcss_mode = Some(match &self.tone {
                Some((switch, tone)) if switch.is_active() => CtcssMode::Tone(tone.hz()),
                _ => CtcssMode::Off,
            });
        }
        Some(candidate)
    }

    fn show_matches(&self, existing: &[Bookmark], hz: u64, save: &gtk4::Button) {
        let mut stations = existing.iter().filter(|b| b.frequency == hz);
        if let Some(first) = stations.next() {
            let more = stations.count();
            let extra = if more == 0 {
                String::new()
            } else {
                format!(" and {more} more")
            };
            self.matches.set_text(&format!(
                "Already bookmarked as {} ({}){extra}. Enter a different name to save another copy.",
                first.name, first.demod_mode
            ));
            self.matches.set_visible(true);
            self.name.set_text("");
            save.set_label("Save separately");
        }
    }
}

impl Ui {
    pub(super) fn bookmark(self: &Rc<Self>, station: Station, reading: CtcssReading) {
        if !self.selected() || self.bookmarks.dialog.upgrade().is_some() {
            return;
        }
        let Some(panel) = self.bookmarks.panel.upgrade() else {
            return;
        };
        let dialog = adw::Dialog::builder()
            .title("Bookmark station")
            .content_width(360)
            .build();
        let (form, save) = Form::build(&dialog, station, reading);
        form.show_matches(&panel.bookmarks.borrow(), station.frequency_hz, &save);
        save.set_sensitive(!form.name.text().trim().is_empty());
        let button = save.downgrade();
        let error = form.error.clone();
        form.name.connect_changed(move |entry| {
            error.set_visible(false);
            if let Some(button) = button.upgrade() {
                button.set_sensitive(!entry.text().trim().is_empty());
            }
        });
        self.bookmarks.dialog.set(Some(&dialog));
        let weak = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.bookmarks.dialog.set(None);
            }
        });
        let weak = Rc::downgrade(self);
        let pending = dialog.downgrade();
        save.connect_clicked(move |button| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.current())
                && button.is_sensitive()
                && let Some(dialog) = pending.upgrade()
                && ui.bookmarks.dialog.upgrade().as_ref() == Some(&dialog)
            {
                ui.save_bookmark(station, &form, button, &dialog);
            }
        });
        dialog.present(Some(&self.rows.grid));
    }

    fn save_bookmark(
        &self,
        station: Station,
        form: &Form,
        save: &gtk4::Button,
        dialog: &adw::Dialog,
    ) {
        let dest = &self.bookmarks;
        let (Some(panel), Some(entry)) = (dest.panel.upgrade(), dest.name_entry.upgrade()) else {
            return;
        };
        let Some(bookmark) = form.candidate(station, &panel.bookmarks.borrow(), save) else {
            return;
        };
        if let Err(error) = panel.append_saved(&entry, bookmark) {
            form.error
                .set_text(&format!("Could not save bookmark. {error}"));
            form.error.set_visible(true);
            return;
        }
        save.set_sensitive(false);
        dialog.close();
        if let Some(overlay) = dest.overlay.upgrade() {
            overlay.add_toast(plain_toast(&format!(
                "Bookmarked {} MHz",
                mhz(station.frequency_hz)
            )));
        }
    }
}
