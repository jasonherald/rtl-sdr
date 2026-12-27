//! Pure schedule choices and labels for the picker and status panel.
use super::super::{AppState, CatcherState, DemodMode, StationChoice};
use jiff::Timestamp;
use sdr_sat::{WefaxChannel, is_active};

/// Preserve even an unknown manual frequency. Only an untuned receiver
/// or a scan may fall back to other channels in the station selection.
#[derive(Clone, Copy)]
pub(super) enum ScheduleScope {
    Frequency(f64),
    Stations(StationChoice),
}

impl ScheduleScope {
    #[allow(
        clippy::cast_precision_loss,
        reason = "catalog frequencies are below 25 MHz"
    )]
    pub(super) fn for_receiver(state: &AppState, choice: StationChoice) -> Self {
        match state.wefax_catcher.borrow().state() {
            CatcherState::Locked { cand, .. } | CatcherState::Imaging { cand, .. } => {
                Self::Frequency(cand.freq_hz as f64)
            }
            CatcherState::Idle
                if !state.wefax_enabled.get() && state.demod_mode.get() == DemodMode::Wefax =>
            {
                Self::Frequency(
                    state.center_frequency.get() + state.last_dispatched_vfo_offset_hz.get(),
                )
            }
            _ => Self::Stations(choice),
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "catalog frequencies are below 25 MHz"
    )]
    fn includes(self, station: &str, hz: u64) -> bool {
        match self {
            Self::Frequency(freq) => (freq - hz as f64).abs() < 0.5,
            Self::Stations(StationChoice::Pinned(name)) => name == station,
            Self::Stations(StationChoice::Auto) => true,
        }
    }
}

fn hhmm(when: Timestamp) -> String {
    let utc = jiff::tz::Offset::UTC.to_datetime(when);
    format!("{:02}:{:02}Z", utc.hour(), utc.minute())
}

pub(super) fn row_status(
    channel: &WefaxChannel,
    now: Timestamp,
    next: Option<Timestamp>,
) -> String {
    if is_active(channel, now) {
        "Scheduled now".into()
    } else if let Some(start) = next {
        format!("Next ~{}", hhmm(start))
    } else {
        "No schedule".into()
    }
}

type Listing = (&'static str, u64, Option<(Timestamp, &'static str)>);

/// Rows are distance ordered. Retain the nearest station on a tie.
pub(super) fn upcoming(
    rows: impl Iterator<Item = Listing>,
    scope: ScheduleScope,
) -> (String, String) {
    let first = rows
        .filter(|(station, hz, _)| scope.includes(station, *hz))
        .filter_map(|(station, _, product)| product.map(|(time, name)| (time, station, name)))
        .min_by_key(|(time, _, _)| *time);
    match first {
        Some((time, station, name)) => (
            format!("Next chart ~{}", hhmm(time)),
            format!("{station} · {name}"),
        ),
        None => ("Next chart".into(), "No schedule available".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdr_sat::{channels_by_distance, next_product};

    fn at(time: &str) -> Timestamp {
        format!("2026-12-31T{time}Z").parse().expect("UTC time")
    }

    #[test]
    fn earliest_product_respects_distance_ties_pins_and_manual_tuning() {
        let now = at("14:01:00");
        let later = at("14:15:00");
        let rows = [
            ("Near", 1, None),
            ("Near", 2, Some((later, "Sea state"))),
            ("Far", 3, Some((now, "Satellite"))),
            ("Farther", 4, Some((now, "Surface"))),
        ];
        let pick = |scope| upcoming(rows.into_iter(), scope).1;
        assert_eq!(
            pick(ScheduleScope::Stations(StationChoice::Auto)),
            "Far · Satellite"
        );
        assert_eq!(
            pick(ScheduleScope::Stations(StationChoice::Pinned("Near"))),
            "Near · Sea state"
        );
        assert_eq!(pick(ScheduleScope::Frequency(4.0)), "Farther · Surface");
        assert_eq!(pick(ScheduleScope::Frequency(1.0)), "No schedule available");
        assert_eq!(
            pick(ScheduleScope::Stations(StationChoice::Pinned("Missing"))),
            "No schedule available"
        );
    }

    #[test]
    fn unknown_manual_frequency_never_inherits_the_pin_or_auto_schedule() {
        let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
        let state = AppState::new_shared(std::sync::mpsc::channel().0, std::sync::Arc::new(config));
        state.demod_mode.set(DemodMode::Wefax);
        state.center_frequency.set(4_234_000.0);
        let channels = channels_by_distance(42.0, -71.0);
        let forecast = |choice| {
            let rows = channels
                .iter()
                .map(|&(name, c, _)| (name, c.freq_hz, next_product(c, at("03:26:00"))));
            upcoming(rows, ScheduleScope::for_receiver(&state, choice))
        };
        for choice in [
            StationChoice::Auto,
            StationChoice::Pinned("NMG New Orleans"),
        ] {
            assert_eq!(forecast(choice).1, "No schedule available");
        }
        state.last_dispatched_vfo_offset_hz.set(1000.0);
        let (title, subtitle) = forecast(StationChoice::Pinned("NMG New Orleans"));
        assert_eq!(title, "Next chart ~03:38Z");
        assert!(subtitle.starts_with("NMF Boston"));
        state.wefax_enabled.set(true);
        assert!(
            forecast(StationChoice::Pinned("NMG New Orleans"))
                .1
                .starts_with("NMG New Orleans")
        );
    }

    #[gtk4::test]
    #[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
    fn manual_tune_selects_the_wefax_schedule_for_the_new_center() {
        use crate::window::{DspToUi, dsp_events};
        libadwaita::init().expect("GTK display");
        let (ctx, _rx) = dsp_events::test_support::manual_tune_from_offset(
            4_235_000,
            crate::sidebar::source_panel::DEVICE_RTLSDR,
        );
        ctx.state.demod_mode.set(DemodMode::Wefax);
        dsp_events::handle_dsp_message(DspToUi::VfoOffsetChanged(0.0), &ctx);
        let channels = channels_by_distance(42.0, -71.0);
        let rows = channels
            .iter()
            .map(|&(name, c, _)| (name, c.freq_hz, next_product(c, at("03:26:00"))));
        let scope = ScheduleScope::for_receiver(&ctx.state, StationChoice::Auto);
        assert!(upcoming(rows, scope).1.starts_with("NMF Boston"));
    }

    #[test]
    fn picker_labels_distinguish_current_future_and_missing_schedules() {
        let channels = channels_by_distance(42.0, -71.0);
        let night = channels
            .iter()
            .find(|row| row.1.freq_hz == 4_235_000)
            .expect("Boston")
            .1;
        let label = |c, now| row_status(c, now, next_product(c, now).map(|p| p.0));
        assert_eq!(label(night, at("02:30:00")), "Scheduled now");
        assert_eq!(label(night, at("23:59:59")), "Next ~02:30Z");
        let empty = WefaxChannel {
            freq_hz: 0,
            windows: &[],
        };
        assert_eq!(label(&empty, at("23:59:59")), "No schedule");
    }
}
