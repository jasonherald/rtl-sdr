//! Timetable display, independent of whether the receiver is running.

use super::{AppState, current_station_choice};
use jiff::Timestamp;
use libadwaita::prelude::*;
use sdr_sat::next_product;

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
