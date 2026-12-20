//! Timetable display, independent of whether the receiver is running.

use super::{
    AppState, CatcherState, DemodMode, Rc, StationChoice, WefaxPanelHandles, adw,
    current_station_choice, glib,
};
use gtk4::prelude::*;
use jiff::Timestamp;
use libadwaita::prelude::*;
use sdr_sat::{WefaxChannel, is_active, next_product};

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

/// A live lock or manual tune takes precedence. While scanning, show the
/// next transmission across the selected stations so the readout stays
/// stable as the receiver steps through frequencies.
#[allow(
    clippy::cast_precision_loss,
    reason = "all catalog frequencies are below 25 MHz"
)]
fn tuned_channel(state: &AppState, handles: &WefaxPanelHandles) -> Option<u64> {
    match state.wefax_catcher.borrow().state() {
        CatcherState::Locked { cand, .. } | CatcherState::Imaging { cand, .. } => {
            Some(cand.freq_hz)
        }
        CatcherState::Idle
            if !state.wefax_enabled.get() && state.demod_mode.get() == DemodMode::Wefax =>
        {
            let tuned = state.center_frequency.get() + state.last_dispatched_vfo_offset_hz.get();
            handles
                .channels
                .borrow()
                .iter()
                .map(|r| r.channel.freq_hz)
                .find(|&hz| (tuned - hz as f64).abs() < 0.5)
        }
        _ => None,
    }
}

fn hhmm(when: Timestamp) -> String {
    let utc = jiff::tz::Offset::UTC.to_datetime(when);
    format!("{:02}:{:02}Z", utc.hour(), utc.minute())
}

fn row_status(channel: &WefaxChannel, now: Timestamp, next: Option<Timestamp>) -> String {
    if is_active(channel, now) {
        "Scheduled now".into()
    } else if let Some(start) = next {
        format!("Next ~{}", hhmm(start))
    } else {
        "No schedule".into()
    }
}

/// Input order breaks ties, so equally timed products favor the nearer
/// station. A known tuned channel takes precedence over the station combo.
fn upcoming(
    rows: impl Iterator<Item = (&'static str, u64, Option<(Timestamp, &'static str)>)>,
    tuned: Option<u64>,
    choice: StationChoice,
) -> Option<(Timestamp, &'static str, &'static str)> {
    rows.filter(|(station, hz, _)| match (tuned, choice) {
        (Some(freq), _) => *hz == freq,
        (None, StationChoice::Pinned(name)) => *station == name,
        (None, StationChoice::Auto) => true,
    })
    .filter_map(|(station, _, product)| product.map(|(time, name)| (time, station, name)))
    .min_by_key(|(time, _, _)| *time)
}

pub(super) fn refresh(state: &AppState, now: Timestamp) {
    let Some(handles) = state.wefax_panel_handles.borrow().clone() else {
        return;
    };
    let tuned = tuned_channel(state, &handles);
    let choice = current_station_choice(state);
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
    let (title, subtitle) = match upcoming(listings, tuned, choice) {
        Some((time, station, name)) => (
            format!("Next chart ~{}", hhmm(time)),
            format!("{station} · {name}"),
        ),
        None => ("Next chart".into(), "No schedule available".into()),
    };
    if handles.next_chart.title() != title {
        handles.next_chart.set_title(&title);
    }
    if handles.next_chart.subtitle().as_deref() != Some(&subtitle) {
        handles.next_chart.set_subtitle(&subtitle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earliest_product_respects_distance_ties_pins_and_manual_tuning() {
        let now: Timestamp = "2026-09-20T14:01:00Z".parse().expect("valid date");
        let later: Timestamp = "2026-09-20T14:15:00Z".parse().expect("valid date");
        let rows = [
            ("Near", 1, None),
            ("Near", 2, Some((later, "Sea state"))),
            ("Far", 3, Some((now, "Satellite"))),
            ("Farther", 4, Some((now, "Surface"))),
        ];
        let pick = |freq, choice| upcoming(rows.into_iter(), freq, choice);
        assert_eq!(
            pick(None, StationChoice::Auto),
            Some((now, "Far", "Satellite"))
        );
        assert_eq!(
            pick(None, StationChoice::Pinned("Near")),
            Some((later, "Near", "Sea state"))
        );
        assert_eq!(
            pick(Some(4), StationChoice::Pinned("Near")),
            Some((now, "Farther", "Surface"))
        );
        assert_eq!(pick(Some(1), StationChoice::Auto), None);
        assert_eq!(pick(None, StationChoice::Pinned("Missing")), None);
    }
}
