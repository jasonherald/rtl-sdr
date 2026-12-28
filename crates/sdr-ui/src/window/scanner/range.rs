//! Range Search uses the scanner switch and DSP poll, with its own
//! readiness snapshot and bounded, session-specific event stream.
use super::{AppState, Rc, adw, glib, spectrum};
use crate::sidebar::scanner_panel::{MODE_RANGE, RangeRows, ScannerPanel};
use adw::prelude::*;
use sdr_scanner::range::{Direction, FrequencyGrid};
use std::cell::{Cell, RefCell};

mod bookmark;
mod form;
mod history;
mod live;
mod preview;
mod selection;
use preview::Preview;

struct Ui {
    state: Rc<AppState>,
    generation: u64,
    rows: RangeRows,
    master: glib::WeakRef<gtk4::Switch>,
    master_row: glib::WeakRef<adw::ActionRow>,
    mode: adw::ComboRow,
    timing: adw::PreferencesGroup,
    active: adw::PreferencesGroup,
    channel: adw::ActionRow,
    status: adw::ActionRow,
    window: adw::ActionRow,
    axis: adw::ActionRow,
    spectrum: Rc<spectrum::SpectrumHandle>,
    preview: RefCell<Preview>,
    original: RefCell<Option<selection::Original>>,
    history: history::View,
    bookmarks: bookmark::Destination,
    updating: Cell<bool>,
    axis_session: Cell<Option<u64>>,
    actions_for: Cell<Option<live::Actions>>,
}

pub(super) fn connect(
    panels: &super::SidebarPanels,
    state: &Rc<AppState>,
    spectrum: &Rc<spectrum::SpectrumHandle>,
    overlay: &adw::ToastOverlay,
) {
    let panel = &panels.scanner;
    let range = &state.range_search;
    let generation = range.generation.get().wrapping_add(1);
    range.generation.set(generation);
    let ui = Rc::new(Ui {
        state: Rc::clone(state),
        generation,
        rows: panel.range.clone(),
        master: panel.master_switch.downgrade(),
        master_row: panel.master_row.downgrade(),
        mode: panel.mode_row.clone(),
        timing: panel.bookmark_timing.clone(),
        active: panel.active_group.clone(),
        channel: panel.active_channel_row.clone(),
        status: panel.state_row.clone(),
        window: panel.window_row.clone(),
        axis: panels.display.scanner_axis_row.clone(),
        spectrum: Rc::clone(spectrum),
        preview: RefCell::default(),
        original: RefCell::default(),
        history: history::View::new(panel.history.clone()),
        bookmarks: bookmark::Destination::new(panels, overlay),
        updating: Cell::default(),
        axis_session: Cell::default(),
        actions_for: Cell::default(),
    });
    if range.selected.get() {
        ui.mode.set_selected(MODE_RANGE);
    }
    ui.setup_form();
    ui.bind_history();
    ui.bind_selection();
    ui.show_mode();
    bind_switches(panel, &ui);
    let _ = panel.range_tick.set(Box::new(move || ui.tick()));
}

fn bind_switches(panel: &ScannerPanel, ui: &Rc<Ui>) {
    let weak = Rc::downgrade(ui);
    panel.mode_row.connect_selected_notify(move |_| {
        if let Some(ui) = weak.upgrade().filter(|u| u.current()) {
            ui.show_mode();
        }
    });
    let weak = Rc::downgrade(ui);
    panel.master_switch.connect_active_notify(move |sw| {
        if let Some(ui) = weak.upgrade().filter(|u| u.selected() && !u.updating.get()) {
            if sw.is_active() {
                ui.start();
            } else {
                ui.stop();
            }
        }
    });
}

impl Ui {
    fn current(&self) -> bool {
        self.generation == self.state.range_search.generation.get()
    }

    fn selected(&self) -> bool {
        self.current() && self.mode.selected() == MODE_RANGE
    }

    fn switch(&self, on: bool, sensitive: bool, label: &str) {
        self.updating.set(true);
        if let Some(row) = self.master_row.upgrade() {
            row.set_subtitle(label);
            row.set_sensitive(sensitive);
        }
        if let Some(sw) = self.master.upgrade() {
            sw.set_sensitive(sensitive);
            sw.set_active(on);
        }
        self.updating.set(false);
    }

    fn show_mode(self: &Rc<Self>) {
        let range = &self.state.range_search;
        if range.live.borrow().is_some() && !self.selected() {
            self.mode.set_selected(MODE_RANGE);
            return;
        }
        let selected = self.selected();
        range.selected.set(selected);
        self.render_history(true);
        let title = if selected { "Range Search" } else { "Scanner" };
        if let Some(row) = self.master_row.upgrade() {
            row.set_title(title);
        }
        if let Some(sw) = self.master.upgrade() {
            sw.update_property(&[gtk4::accessible::Property::Label(title)]);
        }
        self.timing.set_visible(!selected);
        self.rows.grid.set_visible(selected);
        self.rows.timing.set_visible(selected);
        self.rows.exclusions.set_visible(false);
        self.rows
            .actions
            .set_visible(self.actions_for.get().is_some());
        self.active.set_visible(!selected);
        if !selected {
            range.after_pass.set(None);
            self.preview.replace(Preview::default());
            self.status.set_subtitle("Off");
            if let Some(row) = self.master_row.upgrade() {
                row.set_subtitle("Enable rotation through active channels");
                row.set_sensitive(true);
            }
            if let Some(sw) = self.master.upgrade() {
                sw.set_sensitive(true);
            }
        } else if let Some(live) = &*range.live.borrow() {
            if let Some(selection) = range.selection() {
                self.show_grid(&selection, live.window.map(|w| w.total));
                self.show_exclusions(&selection);
            }
            self.show_live(live);
        } else {
            self.edited();
        }
    }

    fn tick(self: &Rc<Self>) {
        if self.current() {
            self.spectrum.selection.refresh(self.selectable_axis());
        }
        if !self.selected() {
            return;
        }
        if self.state.range_search.live.borrow().is_some() {
            self.receive();
        } else {
            self.resume_after_pass();
            self.preview_tick();
        }
        self.render_history(false);
    }

    fn controls(&self, editable: bool) {
        self.mode.set_sensitive(editable);
        self.rows.grid.set_sensitive(editable);
        self.rows.timing.set_sensitive(editable);
        self.rows.exclusions.set_sensitive(editable);
    }
}

fn mhz(hz: u64) -> String {
    format!("{}.{:06}", hz / 1_000_000, hz % 1_000_000)
}

fn direction(grid: FrequencyGrid) -> &'static str {
    match grid.settings().direction {
        Direction::Up => "Up",
        Direction::Down => "Down",
    }
}
