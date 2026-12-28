//! A marked span is an editable, unsaved draft until explicit Start.
use super::{MODE_RANGE, Ui, mhz};
use crate::spectrum::selection::Axis;
use gtk4::prelude::*;
use libadwaita::prelude::*;
use std::rc::Rc;

/// Preserve exact entry text, including incomplete edits.
pub(super) struct Original {
    mode: u32,
    lower: String,
    upper: String,
    spacing: String,
    bandwidth: String,
    direction: u32,
    hang: f64,
    dwell: f64,
}

impl Ui {
    pub(super) fn selectable_axis(&self) -> Option<Axis> {
        let state = &self.state;
        if !self.current()
            || !state.is_running.get()
            || self.master.upgrade()?.is_active()
            || state.range_search.live.borrow().is_some()
            || state.range_search.after_pass.get().is_some()
            || self.original.borrow().is_some()
            || state.scanner_handoff.pending()
            || state.satellite_owns_receiver()
            || state.wefax_enabled.get()
            || state.acars_pending.get()
            || state.acars_enabled.get()
            || state.orbcomm_enabled.get()
            || state.converter_edits_pending.get() != 0
            || state.rates.pending_hz.get().is_some()
            || state.vfo_pending()
            || state.stop_pending()
        {
            return None;
        }
        self.spectrum.selection_axis(state)
    }

    pub(super) fn bind_selection(self: &Rc<Self>) {
        let tool = &self.spectrum.selection;
        let weak = Rc::downgrade(self);
        tool.select.connect_toggled(move |_| {
            if let Some(ui) = weak.upgrade().filter(|u| u.current()) {
                let tool = &ui.spectrum.selection;
                let axis = if tool.select.is_active() {
                    ui.selectable_axis()
                } else {
                    None
                };
                tool.toggle(axis);
            }
        });
        let weak = Rc::downgrade(self);
        tool.search.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade().filter(|u| u.current()) {
                let tool = &ui.spectrum.selection;
                let limits = tool.marked(ui.selectable_axis());
                tool.cancel();
                if let Some((low, high)) = limits {
                    ui.prefill(low, high);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.rows.cancel.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade().filter(|u| u.current()) {
                ui.cancel_selection();
            }
        });
    }

    fn prefill(self: &Rc<Self>, low: u64, high: u64) {
        let rows = &self.rows;
        self.original.replace(Some(Original {
            mode: self.mode.selected(),
            lower: rows.lower.text().into(),
            upper: rows.upper.text().into(),
            spacing: rows.spacing.text().into(),
            bandwidth: rows.bandwidth.text().into(),
            direction: rows.direction.selected(),
            hang: rows.hang.value(),
            dwell: rows.dwell.value(),
        }));
        self.drafting(true);
        self.mode.set_selected(MODE_RANGE);
        rows.lower.set_text(&mhz(low));
        rows.upper.set_text(&mhz(high));
        self.edited();
        if let Some(button) = self.spectrum.selection.sidebar.upgrade()
            && !button.is_active()
        {
            button.emit_clicked();
        }
        rows.lower.grab_focus();
    }

    pub(super) fn drafting(&self, draft: bool) {
        self.rows.cancel.set_visible(draft);
        self.mode.set_sensitive(!draft);
        self.rows.unlock.set_sensitive(!draft);
        self.rows.clear.set_sensitive(!draft);
        self.rows.grid.set_description(
            draft.then_some("Review the selected range. Start saves these settings."),
        );
    }

    fn cancel_selection(&self) {
        let Some(old) = self.original.take() else {
            return;
        };
        let rows = &self.rows;
        rows.lower.set_text(&old.lower);
        rows.upper.set_text(&old.upper);
        rows.spacing.set_text(&old.spacing);
        rows.bandwidth.set_text(&old.bandwidth);
        rows.direction.set_selected(old.direction);
        rows.hang.set_value(old.hang);
        rows.dwell.set_value(old.dwell);
        self.mode.set_selected(old.mode);
        self.drafting(false);
        self.edited();
    }
}
