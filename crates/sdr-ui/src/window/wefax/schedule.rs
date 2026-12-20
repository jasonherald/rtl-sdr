//! Timetable display, independent of whether the receiver is running.

use super::{AppState, Rc, WefaxPanelHandles, adw, current_station_choice, glib};
use gtk4::prelude::*;
use jiff::Timestamp;
use libadwaita::prelude::*;
use sdr_sat::next_product;

pub(super) fn connect(
    page: &adw::PreferencesPage,
    handles: &WefaxPanelHandles,
    state: &Rc<AppState>,
) {
    refresh(state, Timestamp::now());
    let weak = Rc::downgrade(state);
    handles.station_row.connect_selected_notify(move |_| {
        if let Some(state) = weak.upgrade() {
            refresh(&state, Timestamp::now());
        }
    });
    let weak = Rc::downgrade(state);
    page.connect_map(move |_| {
        if let Some(state) = weak.upgrade() {
            refresh(&state, Timestamp::now());
        }
    });
    // Manual tuning needs a live readout even with auto-catch disabled.
    // Keep the timer independent of the scanner and the lifetime of its tune.
    let page = page.downgrade();
    let state = Rc::downgrade(state);
    glib::timeout_add_seconds_local(1, move || {
        let (Some(page), Some(state)) = (page.upgrade(), state.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        if page.is_mapped() {
            refresh(&state, Timestamp::now());
        }
        glib::ControlFlow::Continue
    });
}

mod selection;
use selection::{ScheduleScope, row_status, upcoming};

pub(super) fn refresh(state: &AppState, now: Timestamp) {
    let Some(handles) = state.wefax_panel_handles.borrow().clone() else {
        return;
    };
    let scope = ScheduleScope::for_receiver(state, current_station_choice(state));
    let channels = handles.channels.borrow();
    let listings = channels.iter().map(|row| {
        let next = next_product(row.channel, now);
        let status = row_status(row.channel, now, next.map(|(t, _)| t));
        let subtitle = format!("{} · {status}", row.details);
        if row.widget.subtitle().as_deref() != Some(&subtitle) {
            row.widget.set_subtitle(&subtitle);
        }
        (row.station, row.channel.freq_hz, next)
    });
    let (title, subtitle) = upcoming(listings, scope);
    if handles.next_chart.title() != title {
        handles.next_chart.set_title(&title);
    }
    if handles.next_chart.subtitle().as_deref() != Some(&subtitle) {
        handles.next_chart.set_subtitle(&subtitle);
    }
}
