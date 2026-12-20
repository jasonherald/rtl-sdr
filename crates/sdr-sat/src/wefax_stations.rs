//! Built-in WEFAX (HF radiofax) station catalog + geo/schedule helpers.
//! Mirrors the `KNOWN_SATELLITES` pattern: static domain data + pure
//! functions. Frequencies/schedules transcribed from the published
//! NWS/RFAX schedules. Ground-station catalog (not user-editable in v1).

use jiff::{SignedDuration, Timestamp};

mod timetables;
pub use timetables::KNOWN_WEFAX_STATIONS;

/// One scheduled transmission, including test patterns and bulletins.
#[derive(Clone, Copy, Debug)]
pub struct ScheduledProduct {
    pub start_min_utc: u16,
    pub name: &'static str,
}

/// Daily UTC interval, inclusive at the start and exclusive at the
/// estimated end. An end before the start means the block spans midnight.
#[derive(Clone, Copy, Debug)]
pub struct DailyWindow {
    pub start_min_utc: u16,
    pub end_min_utc: u16,
    pub products: &'static [ScheduledProduct],
}

/// A published frequency in Hz and the sessions it carries.
#[derive(Clone, Copy, Debug)]
pub struct WefaxChannel {
    pub freq_hz: u64,
    pub windows: &'static [DailyWindow],
}

#[derive(Clone, Copy, Debug)]
pub struct WefaxStation {
    pub name: &'static str,
    pub channels: &'static [WefaxChannel],
    pub lat_deg: f64,
    pub lon_deg: f64,
}

/// Great-circle distance between two lat/lon points (km), haversine.
#[must_use]
pub fn great_circle_km(a_lat: f64, a_lon: f64, b_lat: f64, b_lon: f64) -> f64 {
    const R_KM: f64 = 6_371.0;
    let (p1, p2) = (a_lat.to_radians(), b_lat.to_radians());
    let dlat = (b_lat - a_lat).to_radians();
    let dlon = (b_lon - a_lon).to_radians();
    let h = (dlat / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * R_KM * h.sqrt().asin()
}

/// Catalog ranked nearest-first from the user's location (with km).
#[must_use]
pub fn stations_by_distance(user_lat: f64, user_lon: f64) -> Vec<(&'static WefaxStation, f64)> {
    let mut v: Vec<_> = KNOWN_WEFAX_STATIONS
        .iter()
        .map(|s| (s, great_circle_km(user_lat, user_lon, s.lat_deg, s.lon_deg)))
        .collect();
    v.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    v
}

/// Every catalog station+channel flattened into one row per channel,
/// ordered by station distance (nearest first via [`stations_by_distance`])
/// then by channel in catalog order within each station. Feeds the
/// "Fax stations" picker (issue #919): one activatable row per
/// station+channel, so a user can tune-and-camp on a specific frequency
/// rather than auto-scanning.
#[must_use]
pub fn channels_by_distance(
    user_lat: f64,
    user_lon: f64,
) -> Vec<(&'static str, &'static WefaxChannel, f64)> {
    stations_by_distance(user_lat, user_lon)
        .into_iter()
        .flat_map(|(station, km)| {
            station
                .channels
                .iter()
                .map(move |channel| (station.name, channel, km))
        })
        .collect()
}

/// Lowest frequency of the "transitional" [`band_hint`] band; below it a
/// channel is a night band.
const TRANSITIONAL_BAND_MIN_HZ: u64 = 6_000_000;

/// Lowest frequency of the "day" [`band_hint`] band.
const DAY_BAND_MIN_HZ: u64 = 10_000_000;

/// Rough HF-propagation-vs-time-of-day guide for a fax channel's
/// frequency. Lower HF bands (below [`TRANSITIONAL_BAND_MIN_HZ`]) propagate
/// best at night; the highest bands (from [`DAY_BAND_MIN_HZ`] up) favor
/// daylight; the band in between is "transitional" (dawn/dusk, or either
/// depending on solar conditions). A coarse heuristic only — real
/// propagation depends on season, solar activity, and path — but enough to
/// hint "try this one after dark."
#[must_use]
pub fn band_hint(freq_hz: u64) -> &'static str {
    match freq_hz {
        f if f < TRANSITIONAL_BAND_MIN_HZ => "night",
        f if f < DAY_BAND_MIN_HZ => "transitional",
        _ => "day",
    }
}

/// Format a channel frequency for display, e.g. `4235 kHz` or
/// `6340.5 kHz` (trailing `.0` trimmed). All catalog frequencies are
/// rounded to the nearest 100 Hz, so one decimal digit is always enough.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "freq_hz is a WEFAX HF channel (<=30 MHz), well below f64's 2^53 mantissa ceiling"
)]
pub fn format_channel_khz(freq_hz: u64) -> String {
    let khz = freq_hz as f64 / 1_000.0;
    let formatted = format!("{khz:.1}");
    let trimmed = formatted.strip_suffix(".0").unwrap_or(&formatted);
    format!("{trimmed} kHz")
}

/// Minutes past 0000Z for a UTC instant.
#[must_use]
pub fn minute_of_day(now: Timestamp) -> u16 {
    let utc = jiff::tz::Offset::UTC.to_datetime(now);
    let minutes = i16::from(utc.hour()) * 60 + i16::from(utc.minute());
    u16::try_from(minutes).unwrap_or(u16::MAX)
}

/// Scheduled activity is a tuning hint. Only the detector confirms reception.
#[must_use]
pub fn is_active(channel: &WefaxChannel, now: Timestamp) -> bool {
    is_active_at_minute(channel, minute_of_day(now))
}

#[must_use]
pub fn is_active_at_minute(channel: &WefaxChannel, minute: u16) -> bool {
    minute < 1440
        && channel.windows.iter().any(|window| {
            let (start, end) = (window.start_min_utc, window.end_min_utc);
            if start > end {
                minute >= start || minute < end
            } else {
                (start..end).contains(&minute)
            }
        })
}

/// Earliest session start at or after this instant, including tomorrow.
#[must_use]
pub fn next_window_start(channel: &WefaxChannel, now: Timestamp) -> Option<Timestamp> {
    next_daily(now, channel.windows.iter().map(|w| (w.start_min_utc, ()))).map(|(start, ())| start)
}

/// Earliest scheduled product at or after this instant on this frequency.
#[must_use]
pub fn next_product(channel: &WefaxChannel, now: Timestamp) -> Option<(Timestamp, &'static str)> {
    let products = channel.windows.iter().flat_map(|w| w.products);
    next_daily(now, products.map(|p| (p.start_min_utc, p.name)))
}

/// Round up once so a start at this exact instant counts, but even a
/// fraction of a second later the next slot wins. UTC days have no DST.
fn next_daily<T>(now: Timestamp, starts: impl Iterator<Item = (u16, T)>) -> Option<(Timestamp, T)> {
    let utc = jiff::tz::Offset::UTC;
    let dt = utc.to_datetime(now);
    let cutoff = minute_of_day(now) + u16::from(dt.second() != 0 || dt.subsec_nanosecond() != 0);
    let (minute, item) = starts
        .filter(|(m, _)| *m < 1440)
        .map(|(m, item)| (if m < cutoff { m + 1440 } else { m }, item))
        .min_by_key(|(m, _)| *m)?;
    let midnight = utc.to_timestamp(dt.date().at(0, 0, 0, 0)).ok()?;
    let start = midnight
        .checked_add(SignedDuration::from_mins(i64::from(minute)))
        .ok()?;
    Some((start, item))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
