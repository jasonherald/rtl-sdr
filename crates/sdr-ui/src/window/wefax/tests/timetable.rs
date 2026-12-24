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
            UiToDsp::Tune { freq_hz, .. } => Some(freq_hz),
            _ => None,
        })
        .collect();
    assert_eq!(tunes, [12_750_000.0]);
}

fn check_picker_rows(handles: &WefaxPanelHandles) {
    let rows = handles.channels.borrow();
    assert_eq!(rows.len(), 17);
    for row in rows.iter() {
        let hz = row.channel.freq_hz;
        let title = row.widget.title();
        assert!(title.contains(row.station));
        assert!(title.contains(&sdr_sat::format_channel_khz(hz)));
        let text = row.widget.subtitle().expect("channel details");
        assert!(text.contains(" km · ") && text.contains(sdr_sat::band_hint(hz)));
        assert!(text.contains("Scheduled now") || text.contains("Next ~"));
    }
}

fn check_live_timer(panel: &adw::PreferencesPage, handles: &WefaxPanelHandles, state: &AppState) {
    let window = adw::Window::new();
    window.set_content(Some(panel));
    window.present();
    state.center_frequency.set(5_000_000.0);
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while handles.next_chart.subtitle().as_deref() != Some("No schedule available") {
        assert!(
            std::time::Instant::now() < deadline,
            "timetable did not update"
        );
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    window.close();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_wefax_timetable_tracks_channel_selection_and_utc_boundaries() {
    adw::init().expect("GTK display");
    let (state, rx) = receiver();
    let panels = crate::sidebar::build_panels();
    let handles = &panels.wefax.handles;
    let overlay = adw::ToastOverlay::new();
    let (deps, _) = widget_deps(&state, &panels, &overlay);
    connect_wefax_panel(&panels, &state, &deps.tune, &overlay);
    check_picker_rows(handles);
    let boston = handles
        .station_names
        .borrow()
        .iter()
        .position(|s| *s == "NMF Boston")
        .expect("Boston in combo");
    handles.next_chart.set_title("Waiting for signal");
    handles
        .station_row
        .set_selected(u32::try_from(boston + 1).expect("row index"));
    assert!(handles.next_chart.title().starts_with("Next chart ~"));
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
    check_live_timer(&panels.wefax.widget, handles, &state);
    assert!(!state.wefax_enabled.get());
    assert!(rx.try_recv().is_err());
}
