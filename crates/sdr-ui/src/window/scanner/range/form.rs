use super::preview::Preview;
use super::{Ui, direction, mhz};
use crate::state::range_search::{Edit, Selection};
use libadwaita::{self as adw, prelude::*};
use sdr_scanner::range::{Direction, FrequencyGrid, RangeSettings};
use sdr_scanner::range::{parse_khz, parse_mhz};
use std::{fmt::Write, rc::Rc};

fn khz(value: u32) -> String {
    format!("{}.{:03}", value / 1000, value % 1000)
}

impl Ui {
    fn restore_settings(&self) {
        let rows = &self.rows;
        let saved = self.state.range_search.selection();
        let settings = saved.map_or_else(
            || RangeSettings::new(0, 0),
            |s| {
                let settings = s.grid.settings();
                rows.lower.set_text(&mhz(settings.lower_hz));
                rows.upper.set_text(&mhz(settings.upper_hz));
                settings
            },
        );
        rows.spacing.set_text(&khz(settings.spacing_hz));
        rows.bandwidth.set_text(&khz(settings.bandwidth_hz));
        rows.direction
            .set_selected(u32::from(settings.direction == Direction::Down));
        rows.hang.set_value(f64::from(settings.hang_ms));
        rows.dwell.set_value(f64::from(settings.dwell_ms));
    }

    pub(super) fn setup_form(self: &Rc<Self>) {
        self.restore_settings();
        let rows = &self.rows;
        for row in [&rows.lower, &rows.upper, &rows.spacing, &rows.bandwidth] {
            let weak = Rc::downgrade(self);
            row.connect_changed(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.edited();
                }
            });
        }
        for row in [&rows.dwell, &rows.hang] {
            let weak = Rc::downgrade(self);
            row.connect_value_notify(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.edited();
                }
            });
        }
        let weak = Rc::downgrade(self);
        rows.direction.connect_selected_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.edited();
            }
        });
        let weak = Rc::downgrade(self);
        rows.unlock.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.unlock();
            }
        });
        let weak = Rc::downgrade(self);
        rows.clear.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.confirm_clear();
            }
        });
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "bounded whole millisecond adjustments"
    )]
    pub(super) fn grid(&self) -> Result<FrequencyGrid, String> {
        let rows = &self.rows;
        let lower_hz = parse_mhz(&rows.lower.text()).map_err(|_| "Enter the lower limit in MHz")?;
        let upper_hz = parse_mhz(&rows.upper.text()).map_err(|_| "Enter the upper limit in MHz")?;
        let spacing_hz = parse_khz(&rows.spacing.text()).map_err(|_| "Enter the spacing in kHz")?;
        let bandwidth_hz =
            parse_khz(&rows.bandwidth.text()).map_err(|_| "Enter the NFM width in kHz")?;
        RangeSettings {
            lower_hz,
            upper_hz,
            spacing_hz,
            bandwidth_hz,
            direction: if rows.direction.selected() == 0 {
                Direction::Up
            } else {
                Direction::Down
            },
            dwell_ms: rows.dwell.value().round() as u32,
            hang_ms: rows.hang.value().round() as u32,
        }
        .grid()
        .map_err(|e| e.to_string())
    }

    pub(super) fn edited(&self) {
        if !self.selected() || self.state.range_search.live.borrow().is_some() {
            return;
        }
        self.rows.exclusions.set_visible(false);
        self.rows.upper.remove_css_class("warning");
        self.rows.preview.remove_css_class("error");
        self.rows.preview.set_title("Preview");
        match self.grid() {
            Ok(grid) => {
                self.preview.replace(Preview::changed(grid));
                self.rows.preview.set_subtitle("Updating range…");
                self.switch(false, false, "Checking the range…");
            }
            Err(error) => {
                self.preview.replace(Preview::default());
                self.rows.preview.set_subtitle(&error);
                self.rows.preview.add_css_class("error");
                self.switch(false, false, &error);
            }
        }
    }

    pub(super) fn show_grid(&self, selection: &Selection, windows: Option<usize>) {
        let grid = selection.grid;
        let mut centers = grid.centers();
        let first = centers.next().unwrap_or_default();
        let last = centers.next_back().unwrap_or(first);
        let upper = grid.settings().upper_hz;
        let mut info = format!(
            "{} · {} to {} MHz\n{} centers · {} locked\n{} kHz step",
            direction(grid),
            mhz(first),
            mhz(last),
            grid.count(),
            selection.lockouts.len(),
            khz(grid.settings().spacing_hz)
        );
        if let Some(n) = windows {
            let _ = write!(info, " · {n} {}", if n == 1 { "window" } else { "windows" });
        }
        if !grid.contains_hz(upper) {
            self.rows.upper.add_css_class("warning");
            info.push_str("\nUpper limit falls between steps");
        }
        self.rows.preview.set_subtitle(&info);
    }

    pub(super) fn show_exclusions(&self, selection: &Selection) {
        let rows = &self.rows;
        rows.exclusions.set_visible(!selection.lockouts.is_empty());
        let model = gtk4::StringList::new(&[]);
        for hz in &selection.lockouts {
            model.append(&format!("{} MHz", mhz(*hz)));
        }
        rows.locked.set_model(Some(&model));
        rows.locked.set_selected(0);
    }

    fn unlock(&self) {
        let edit = self.preview.borrow().selection.as_ref().and_then(|s| {
            let i = self.rows.locked.selected() as usize;
            s.lockouts.iter().nth(i).map(|&hz| Edit::Unlock(s.grid, hz))
        });
        if let Some(edit) = edit {
            self.apply_edit(edit);
        }
    }

    fn confirm_clear(self: &Rc<Self>) {
        let Some(grid) = self.preview.borrow().selection.as_ref().map(|s| s.grid) else {
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading("Clear all lockouts?")
            .body("Every locked frequency on this grid will become eligible again.")
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("clear", "Clear all");
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("clear"), move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.apply_edit(Edit::Clear(grid));
            }
        });
        dialog.present(Some(&self.rows.clear));
    }

    fn apply_edit(&self, edit: Edit) {
        if !self.selected() || self.state.range_search.live.borrow().is_some() {
            return;
        }
        match self.state.range_search.apply(edit, |_| {}) {
            Ok(()) => self.edited(),
            Err(error) => self.rows.preview.set_subtitle(&error.to_string()),
        }
    }
}
