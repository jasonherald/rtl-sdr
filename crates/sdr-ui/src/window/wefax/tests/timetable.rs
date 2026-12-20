use super::*;

fn at(time: &str) -> jiff::Timestamp {
    format!("2026-12-31T{time}Z").parse().expect("UTC time")
}

fn channel_row(handles: &WefaxPanelHandles, freq: u64) -> adw::ActionRow {
    handles
        .channels
        .borrow()
        .iter()
        .find(|r| r.channel.freq_hz == freq)
        .expect("catalog channel")
        .widget
        .clone()
}

fn assert_day_channel_tune(rx: &mpsc::Receiver<UiToDsp>) {
    let tunes: Vec<_> = rx
        .try_iter()
        .filter_map(|msg| match msg {
            UiToDsp::Tune(hz) => Some(hz),
            _ => None,
        })
        .collect();
    assert_eq!(tunes, [12_750_000.0]);
}

#[test]
#[ignore = "requires a GTK display (can use gtk4-broadwayd)"]
fn gtk_wefax_timetable_tracks_channel_selection_and_utc_boundaries() {
    adw::init().expect("GTK display");
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let handles = &panels.wefax.handles;
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    connect_wefax_panel(&panels, &state, &deps.tune, &overlay);
    assert_eq!(handles.channels.borrow().len(), 17);
    let boston = handles
        .station_names
        .borrow()
        .iter()
        .position(|s| *s == "NMF Boston")
        .expect("Boston in combo");
    handles
        .station_row
        .set_selected(u32::try_from(boston + 1).expect("row index"));
    schedule::refresh(&state, at("03:26:00"));
    assert_eq!(handles.next_chart.title(), "Next chart ~03:38Z");
    let subtitle = handles.next_chart.subtitle().expect("station and product");
    assert!(subtitle.contains("NMF Boston") && subtitle.contains("part 2"));
    let night = channel_row(handles, 4_235_000);
    let day = channel_row(handles, 12_750_000);
    assert!(night.subtitle().expect("status").contains("Scheduled now"));
    assert!(day.subtitle().expect("status").contains("Next ~14:00Z"));
    assert!(rx.try_recv().is_err(), "timetable display must not tune");
    adw::prelude::ActionRowExt::activate(&day);
    assert_day_channel_tune(&rx);
    schedule::refresh(&state, at("03:26:00"));
    assert_eq!(handles.next_chart.title(), "Next chart ~14:00Z");
    assert!(
        handles
            .next_chart
            .subtitle()
            .expect("product")
            .ends_with("Test pattern")
    );
    schedule::refresh(&state, at("14:00:01"));
    assert!(day.subtitle().expect("status").contains("Scheduled now"));
    assert!(night.subtitle().expect("status").contains("Next ~02:30Z"));
    assert_eq!(handles.next_chart.title(), "Next chart ~14:05Z");
    assert!(!state.wefax_enabled.get());
    assert!(rx.try_recv().is_err());
}
