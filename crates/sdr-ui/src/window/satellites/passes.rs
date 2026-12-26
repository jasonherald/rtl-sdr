//! Pass-list surface: the `DisplayedPass` row records, pass-row
//! rebuild + bell / play buttons, TLE force-refresh, and the ZIP
//! ground-station lookup. Split out of `window/satellites.rs` per the
//! Codacy 500-NLOC file gate on PR #844.

use gtk4::prelude::*;
use libadwaita::prelude::*;

use super::super::{Rc, RefCell, TuneFn, adw, gio, glib, sidebar};

/// One pass row + its source `Pass` so the 1 Hz ticker can refresh
/// the title without re-running pass enumeration. The optional bell
/// `ToggleButton` is held so the watch-toggle handler can mirror the
/// active state across every row whose satellite matches — multiple
/// NOAA 19 passes in the visible list must all reflect the same
/// subscription state. `None` for off-catalog passes (no NORAD id →
/// no notify).
pub(super) struct DisplayedPass {
    pub(super) row: adw::ActionRow,
    pub(super) pass: sdr_sat::Pass,
    pub(super) bell_btn: Option<gtk4::ToggleButton>,
    pub(super) recording: Option<super::filters::PassMenu>,
}

/// Build the pass-list recompute closure. Built unconditionally —
/// when the TLE cache is unavailable it's a no-op so the lat/lon/alt
/// notify handlers can call it without branching; with a cache it does
/// the real pass-enumeration + row-rebuild work.
pub(super) fn build_recompute(
    cache: Option<&std::sync::Arc<sdr_sat::TleCache>>,
    panel_weak: &sidebar::satellites_panel::SatellitesPanelWeak,
    displayed: &Rc<RefCell<Vec<DisplayedPass>>>,
    tune_to_satellite: &Rc<TuneFn>,
    watched: &Rc<RefCell<std::collections::HashSet<u32>>>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
) -> Rc<dyn Fn()> {
    // `recompute` is built unconditionally — when the cache is
    // unavailable it's a no-op so the lat/lon/alt notify handlers
    // can call it without branching. When the cache is available
    // it does the real pass-enumeration + row-rebuild work.
    let recompute: Rc<dyn Fn()> = if let Some(cache) = cache {
        let cache_recompute = std::sync::Arc::clone(cache);
        let panel_weak_recompute = panel_weak.clone();
        let displayed_recompute = Rc::clone(displayed);
        let tune_for_recompute = Rc::clone(tune_to_satellite);
        let watched_for_recompute = Rc::clone(watched);
        let config_for_recompute = std::sync::Arc::clone(config);
        // Resolve this immutable startup setting once for the whole
        // panel. Rebuilding pass rows never reads or parses the map.
        let catalog = sdr_sat::SatelliteCatalog::new(&config.satellite_overrides());
        Rc::new(move || {
            let Some(panel) = panel_weak_recompute.upgrade() else {
                return;
            };
            rebuild_pass_rows(
                &panel,
                &cache_recompute,
                &displayed_recompute,
                &tune_for_recompute,
                &watched_for_recompute,
                &config_for_recompute,
                &catalog,
            );
        })
    } else {
        // No cache → no enumeration. Lat/lon/alt notify handlers
        // still call this on every change; making it a no-op
        // keeps the call sites branch-free.
        Rc::new(|| {})
    };
    // Initial paint — show passes immediately if we already have
    // cached TLEs from a prior session. (No-op when cache is None.)
    recompute();
    recompute
}

/// What a TLE refresh needs, shared by the manual click and the
/// automatic check so both run the same code.
pub(super) struct TleRefresher {
    cache: std::sync::Arc<sdr_sat::TleCache>,
    config: std::sync::Arc<sdr_config::ConfigManager>,
    panel_weak: sidebar::satellites_panel::SatellitesPanelWeak,
    recompute: Rc<dyn Fn()>,
    state: Rc<crate::state::AppState>,
}

impl TleRefresher {
    /// Whether an automatic refresh would have anything to fetch: a
    /// known satellite without a fresh cache file, or a stale Orbcomm
    /// group. Read from the cache files (disk only), which is what
    /// notices a satellite whose last fetch failed, a cleared cache
    /// directory, and a failed group fetch.
    fn anything_stale(&self) -> bool {
        sdr_sat::KNOWN_SATELLITES
            .iter()
            .any(|known| self.cache.needs_refresh(known.norad_id))
            || crate::sidebar::orbcomm_panel::orbcomm_tles_stale(&self.state)
    }
}

/// Refresh button — re-download every known satellite's TLE on a worker
/// thread, update the timestamp row, and rebuild the pass list. Returns
/// the refresher so [`schedule_tle_auto_refresh`] runs the very same
/// code; `None` without a TLE cache (the button was already disabled by
/// `init_tle_cache`, so there is nothing to wire).
pub(super) fn wire_tle_refresh_button(
    panel: &sidebar::satellites_panel::SatellitesPanel,
    cache: Option<&std::sync::Arc<sdr_sat::TleCache>>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    panel_weak: &sidebar::satellites_panel::SatellitesPanelWeak,
    recompute: &Rc<dyn Fn()>,
    state: &Rc<crate::state::AppState>,
) -> Option<Rc<TleRefresher>> {
    let refresher = Rc::new(TleRefresher {
        cache: std::sync::Arc::clone(cache?),
        config: std::sync::Arc::clone(config),
        panel_weak: panel_weak.clone(),
        recompute: Rc::clone(recompute),
        state: Rc::clone(state),
    });
    let on_click = Rc::clone(&refresher);
    // A click always means "do the network round trip now": force.
    panel
        .refresh_button
        .connect_clicked(move |_| start_tle_refresh(&on_click, true));
    Some(refresher)
}

/// Run one TLE refresh: spinner on and button insensitive for its
/// length, the sweep on the blocking pool, then the completion side.
/// `force` fetches every satellite (a manual click); without it only
/// the ones whose cache file is stale are fetched (an automatic check).
/// Same `spawn_future_local` + `spawn_blocking` pattern as the
/// `RadioReference` search button.
fn start_tle_refresh(deps: &Rc<TleRefresher>, force: bool) {
    let Some(panel) = deps.panel_weak.upgrade() else {
        return;
    };
    panel.refresh_spinner.set_visible(true);
    panel.refresh_spinner.start();
    panel.refresh_button.set_sensitive(false);

    let cache_task = std::sync::Arc::clone(&deps.cache);
    let deps = Rc::clone(deps);
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || refresh_all_tles(&cache_task, force)).await;

        let Some(panel) = deps.panel_weak.upgrade() else {
            return;
        };
        panel.refresh_spinner.stop();
        panel.refresh_spinner.set_visible(false);
        panel.refresh_button.set_sensitive(true);

        finish_tle_refresh(&panel, &deps.config, &deps.recompute, result);
        // Also refresh the Orbcomm TLE group — same refresh, same
        // "fresh elements" intent. Off the GTK thread; a no-op if the
        // platform never gave us a cache. It takes the same `force`: a
        // manual click always hits the network, an automatic check
        // skips a group cache that is still fresh.
        crate::sidebar::orbcomm_panel::refresh_orbcomm_tles(&deps.state, force);
    });
}

/// How often the running app re-checks whether the TLEs are stale.
const TLE_AUTO_REFRESH_CHECK: std::time::Duration = std::time::Duration::from_secs(3600);

/// Refresh the TLEs automatically once they are more than a day old:
/// checked at launch and hourly while running. Previously they were only
/// refreshed by hand, so pass predictions and the Doppler tracker (which
/// reads cached TLEs only) could run on elements weeks out of date. This
/// runs the Refresh button's own code (spinner, timestamp, pass
/// recompute, Orbcomm group) so a manual and an automatic refresh can't
/// diverge, and skips a check while a refresh is already running (the
/// button is insensitive for its length).
///
/// Whether a refresh is due is read from the cache files, not from the
/// "last refreshed" stamp ([`TleRefresher::anything_stale`]), and the
/// automatic refresh does not force: a satellite whose cache file is
/// still fresh is skipped. So a satellite whose fetch failed, a cleared
/// cache directory, or a failed Orbcomm group fetch is picked up at the
/// next check, and retrying costs one request per item still stale, not
/// a full sweep. `refresher` is `None` without a TLE cache; nothing is
/// scheduled.
pub(super) fn schedule_tle_auto_refresh(refresher: Option<Rc<TleRefresher>>) {
    let Some(refresher) = refresher else {
        return;
    };
    let check = move || {
        let Some(panel) = refresher.panel_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if sidebar::satellites_panel::tle_auto_refresh_should_start(
            panel.refresh_button.is_sensitive(),
            refresher.anything_stale(),
        ) {
            let last = sidebar::satellites_panel::load_tle_last_refresh(&refresher.config);
            tracing::info!(
                ?last,
                "cached TLEs are stale or missing — refreshing automatically"
            );
            start_tle_refresh(&refresher, false);
        }
        glib::ControlFlow::Continue
    };
    let at_launch = check.clone();
    glib::idle_add_local_once(move || {
        let _ = at_launch();
    });
    glib::timeout_add_local(TLE_AUTO_REFRESH_CHECK, check);
}

/// ZIP code → lat/lon shortcut. Both `apply` (apply-button click /
/// Enter when the apply button is sensitive) and `entry_activated`
/// (Enter, unconditional) are wired to the same closure, deduped by
/// an in-flight flag. Split out per the 50-NLOC gate (#817).
pub(super) fn wire_zip_lookup(
    panel: &sidebar::satellites_panel::SatellitesPanel,
    panel_weak: &sidebar::satellites_panel::SatellitesPanelWeak,
) {
    // ZIP code → lat/lon shortcut. We wire BOTH `apply` (apply
    // button click / Enter when apply-button is sensitive) and
    // `entry_activated` (Enter, unconditional), then dedupe by an
    // "in-flight" flag — `apply` won't fire if AdwEntryRow's
    // internal "has the text been edited?" tracking is in a state
    // where the apply button is insensitive, but `entry_activated`
    // fires on Enter regardless. Belt-and-braces is cheaper than
    // chasing libadwaita's internal sensitivity rules.
    //
    // Result text goes to `zip_status_row` (AdwEntryRow has no
    // subtitle slot of its own). Wired regardless of TLE cache
    // availability — the ZIP lookup is independent.
    let in_flight: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));
    let run_lookup: Rc<dyn Fn(adw::EntryRow)> = {
        let panel_weak_zip = panel_weak.clone();
        let in_flight_run = Rc::clone(&in_flight);
        Rc::new(move |entry: adw::EntryRow| {
            on_zip_lookup_requested(&entry, &panel_weak_zip, &in_flight_run);
        })
    };
    // Wire both signal paths to the same closure: `apply` for
    // the apply button click (when libadwaita has flagged the
    // text as edited), `entry-activated` for raw Enter keys
    // (always fires, regardless of edit state).
    {
        let run = Rc::clone(&run_lookup);
        panel.zip_row.connect_apply(move |entry| run(entry.clone()));
    }
    {
        let run = Rc::clone(&run_lookup);
        panel
            .zip_row
            .connect_entry_activated(move |entry| run(entry.clone()));
    }
}

/// One ZIP-lookup run: in-flight dedupe, trim, kick the async chain,
/// and re-enable the row + paint the status when the result lands.
/// Split out per the 50-NLOC gate (#817).
fn on_zip_lookup_requested(
    entry: &adw::EntryRow,
    panel_weak_zip: &sidebar::satellites_panel::SatellitesPanelWeak,
    in_flight_run: &Rc<std::cell::Cell<bool>>,
) {
    if in_flight_run.get() {
        tracing::debug!("Satellites: ZIP lookup ignored — already in flight");
        return;
    }
    let Some(panel) = panel_weak_zip.upgrade() else {
        return;
    };
    // Trim once, here, so the trimmed value is what
    // flows through the lookup. `lookup_us_zip` does its
    // own trim internally too, but a paste of "  24068 "
    // showing up as `length=8` in the debug log reads
    // worse than `length=5`.
    let zip = entry.text().trim().to_string();
    if zip.is_empty() {
        // Empty entry — nothing to do; treat as a no-op so a
        // stray Enter doesn't reset the status row.
        return;
    }
    in_flight_run.set(true);
    tracing::debug!("Satellites: ZIP lookup triggered (length={})", zip.len());
    entry.set_sensitive(false);
    panel.zip_status_row.set_title("Looking up…");

    let panel_weak_done = panel_weak_zip.clone();
    let in_flight_done = Rc::clone(in_flight_run);
    let zip_for_task = zip.clone();
    glib::spawn_future_local(async move {
        // Chain the two lookups on the worker thread so the
        // UI side just gets one result. ZIP failure is fatal
        // for this run; elevation failure is logged and
        // demoted to `Ok(_, None)` — altitude is best-effort
        // since it barely matters for pass prediction
        // anyway, and we'd rather populate lat/lon than
        // leave the user staring at an error toast.
        let result = gio::spawn_blocking(move || lookup_zip_and_elevation(&zip_for_task)).await;

        in_flight_done.set(false);
        let Some(panel) = panel_weak_done.upgrade() else {
            return;
        };
        panel.zip_row.set_sensitive(true);

        match result {
            Ok(Ok((loc, elevation))) => apply_zip_result(&panel, loc, elevation),
            Ok(Err(e)) => {
                // Don't include the ZIP in the log — user
                // location data, already surfaced inline in
                // the status row. Provider error alone is
                // enough.
                tracing::warn!("ZIP lookup failed: {e}");
                panel.zip_status_row.set_title(&e.to_string());
            }
            Err(_) => {
                tracing::warn!("ZIP lookup task panicked");
                panel
                    .zip_status_row
                    .set_title("Lookup failed: background task panicked");
            }
        }
    });
}

/// Chain the ZIP → lat/lon and elevation lookups on the worker
/// thread so the UI side gets one result. ZIP failure is fatal for
/// the run; elevation failure is logged (without lat/lon — user
/// location data) and demoted to `Err(String)` so the provider error
/// still reaches the UI while lat/lon populate anyway — altitude is
/// best-effort and barely matters for pass prediction.
#[allow(clippy::type_complexity)]
fn lookup_zip_and_elevation(
    zip: &str,
) -> Result<(sdr_sat::PostalLocation, Result<f64, String>), sdr_sat::PostalLookupError> {
    let loc = sdr_sat::lookup_us_zip(zip)?;
    let elevation = match sdr_sat::lookup_elevation_m(loc.lat_deg, loc.lon_deg) {
        Ok(m) => Ok(m),
        Err(e) => {
            tracing::warn!("elevation lookup failed: {e}");
            Err(e.to_string())
        }
    };
    Ok((loc, elevation))
}

/// Apply a successful ZIP lookup to the station rows. Order matters
/// slightly: setting lat/lon/alt fires `value-notify`, which persists
/// the value and triggers `recompute`; three recomputes back-to-back
/// are sub-millisecond each. An elevation failure leaves altitude
/// alone but surfaces the provider error so the user knows what to
/// try next.
fn apply_zip_result(
    panel: &sidebar::satellites_panel::SatellitesPanel,
    loc: sdr_sat::PostalLocation,
    elevation: Result<f64, String>,
) {
    panel.lat_row.set_value(loc.lat_deg);
    panel.lon_row.set_value(loc.lon_deg);
    let where_text = if loc.region.is_empty() {
        loc.place
    } else {
        format!("{place}, {region}", place = loc.place, region = loc.region)
    };
    let status = match elevation {
        Ok(alt_m) => {
            panel.alt_row.set_value(alt_m);
            format!("Resolved: {where_text} ({alt_m:.0} m)")
        }
        Err(e) => format!("Resolved: {where_text} (altitude unchanged: {e})"),
    };
    panel.zip_status_row.set_title(&status);
}

/// Refresh every catalog satellite's TLE and tally the sweep. Blocking
/// (network + disk): runs on the blocking pool.
///
/// With `force` (a manual Refresh click) every satellite is fetched —
/// NOT `tle_text`, whose fresh-cache fast path would let a click mark
/// "Last refreshed: now" without any network round trip. Without it (an
/// automatic check) a satellite whose cache file is still fresh is
/// skipped, so the retry after a partial sweep refetches only what is
/// still stale. Either way a satellite counts as refreshed only once its
/// elements are on disk, which is all pass prediction and Doppler read.
///
/// A per-satellite failure is logged and tallied, not fatal, so a single
/// decommissioned / rate-limited entry can't break the whole refresh;
/// only a sweep that refreshed nothing is an `Err` (the last error).
fn refresh_all_tles(
    cache: &std::sync::Arc<sdr_sat::TleCache>,
    force: bool,
) -> Result<sidebar::satellites_panel::TleSweep, sdr_sat::TleCacheError> {
    sidebar::satellites_panel::sweep_tles(sdr_sat::KNOWN_SATELLITES, |known| {
        // `Ok(true)`: fetched. `Ok(false)`: already fresh, skipped.
        let fetched = if force {
            cache.force_refresh_persisted(known.norad_id).map(|()| true)
        } else {
            cache.refresh_if_stale_persisted(known.norad_id)
        };
        fetched.inspect_err(|e| {
            tracing::warn!(
                "TLE refresh for {} (NORAD {}) failed: {e}",
                known.name,
                known.norad_id,
            );
        })
    })
}

/// Completion side of a TLE refresh: re-enumerate passes, and persist
/// the new timestamp only for a sweep that was complete and really
/// fetched something ([`TleSweep::advances_stamp`]). A partial sweep
/// says so on the last-refresh row; its failed satellites stay stale on
/// disk, so the hourly check retries them. A failed sweep (or a
/// panicked background task) surfaces its error there.
///
/// [`TleSweep::advances_stamp`]: sidebar::satellites_panel::TleSweep::advances_stamp
fn finish_tle_refresh(
    panel: &sidebar::satellites_panel::SatellitesPanel,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    recompute: &Rc<dyn Fn()>,
    result: Result<
        Result<sidebar::satellites_panel::TleSweep, sdr_sat::TleCacheError>,
        Box<dyn std::any::Any + Send>,
    >,
) {
    use sidebar::satellites_panel::{
        format_last_refresh, format_partial_refresh, save_tle_last_refresh,
    };

    match result {
        Ok(Ok(sweep)) => {
            if sweep.advances_stamp() {
                save_tle_last_refresh(config, jiff::Timestamp::now());
            }
            let subtitle = if sweep.is_complete() {
                format_last_refresh(config)
            } else {
                tracing::warn!(
                    ?sweep,
                    "TLE refresh incomplete — some satellites still stale"
                );
                format_partial_refresh(sweep)
            };
            panel.last_refresh_row.set_subtitle(&subtitle);
            recompute();
        }
        Ok(Err(e)) => {
            tracing::warn!("TLE refresh failed: {e}");
            panel
                .last_refresh_row
                .set_subtitle(&format!("Refresh failed: {e}"));
        }
        Err(_) => {
            tracing::warn!("TLE refresh task panicked");
            panel
                .last_refresh_row
                .set_subtitle("Refresh failed: background task panicked");
        }
    }
}

/// Rebuild the upcoming-passes list: drop the previous rows, run a
/// fresh SGP4 enumeration for the panel's ground station, and build
/// one row (title/subtitle + play + bell) per pass. Split out per the
/// 50-NLOC gate (#817).
fn rebuild_pass_rows(
    panel: &sidebar::satellites_panel::SatellitesPanel,
    cache: &std::sync::Arc<sdr_sat::TleCache>,
    displayed: &Rc<RefCell<Vec<DisplayedPass>>>,
    tune: &Rc<TuneFn>,
    watched: &Rc<RefCell<std::collections::HashSet<u32>>>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    catalog: &sdr_sat::SatelliteCatalog,
) {
    use sdr_sat::GroundStation;
    use sidebar::satellites_panel::enumerate_upcoming_passes;

    // Drop the previous pass rows — these are throwaway,
    // built fresh per recompute.
    for entry in displayed.borrow_mut().drain(..) {
        panel.passes_group.remove(&entry.row);
    }
    // `passes_status_row` is the always-present empty-state
    // placeholder. We toggle its *visibility* rather than
    // detach + reattach. Once a widget is unparented, its
    // last strong ref lives only on the SatellitesPanel
    // struct — and that struct is dropped when
    // `build_window` returns. Toggling visibility keeps the
    // row parented (and therefore alive) for the lifetime
    // of the window.
    let station = GroundStation::new(
        panel.lat_row.value(),
        panel.lon_row.value(),
        panel.alt_row.value(),
    );
    let now = jiff::Timestamp::now();
    let passes = enumerate_upcoming_passes(cache, &station, now);

    if passes.is_empty() {
        panel.passes_status_row.set_visible(true);
        return;
    }

    panel.passes_status_row.set_visible(false);
    let filters = sidebar::satellites_panel::filters::RecordingFilters::load(config);
    let mut new_rows = Vec::with_capacity(passes.len());
    for pass in passes {
        let row = build_pass_row(&pass, now, tune, catalog);
        // 🔔 watch-toggle (#510) — per-satellite, NOT
        // per-pass. Toggling on row N flips the user's
        // subscription for THIS satellite. Mirrored across
        // sibling rows in the toggle handler so two rows
        // of the same satellite (NOAA 19 typically has 4-6
        // passes per day) stay in sync. `None` for
        // off-catalog passes — no NORAD id, no
        // notification target, no button.
        let bell_btn = build_pass_bell_button(&row, &pass, watched, config, displayed);
        let recording = super::filters::PassMenu::attach(&row, &pass, &filters);
        panel.passes_group.add(&row);
        new_rows.push(DisplayedPass {
            row,
            pass,
            bell_btn,
            recording,
        });
    }
    *displayed.borrow_mut() = new_rows;
}

/// 🔔 watch-toggle (#510) — per-satellite, NOT per-pass. Toggling on
/// row N flips the user's subscription for THIS satellite; the toggle
/// handler mirrors the active state across sibling rows (NOAA 19
/// typically has 4-6 passes per day) so they stay in sync. Returns
/// `None` for off-catalog passes — no NORAD id, no notification
/// target, no button.
pub(super) fn build_pass_bell_button(
    row: &adw::ActionRow,
    pass: &sdr_sat::Pass,
    watched: &Rc<RefCell<std::collections::HashSet<u32>>>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    displayed: &Rc<RefCell<Vec<DisplayedPass>>>,
) -> Option<gtk4::ToggleButton> {
    use sidebar::satellites_panel::norad_id_for_pass;

    let norad_id = norad_id_for_pass(pass)?;
    let initial_active = watched.borrow().contains(&norad_id);
    let bell_btn = gtk4::ToggleButton::builder()
        .icon_name("alarm-symbolic")
        .active(initial_active)
        .tooltip_text(format!(
            "Notify before {} passes (T-pre-pass alert)",
            pass.satellite,
        ))
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    let a11y_label = format!("Notify before {} passes", pass.satellite);
    bell_btn.update_property(&[gtk4::accessible::Property::Label(a11y_label.as_str())]);
    let watched_for_toggle = Rc::clone(watched);
    let config_for_toggle = std::sync::Arc::clone(config);
    // `Weak` (not strong `Rc`) breaks the cycle:
    // bell_btn → handler closure → Rc → Vec
    // <DisplayedPass> → bell_btn. With a strong ref
    // here, removing rows from `passes_group`
    // wouldn't drop the bell_btn, which would keep
    // the closure (and the Vec) pinned forever.
    let displayed_for_toggle = Rc::downgrade(displayed);
    bell_btn.connect_toggled(move |b| {
        on_pass_bell_toggled(
            b,
            norad_id,
            &watched_for_toggle,
            &config_for_toggle,
            &displayed_for_toggle,
        );
    });
    row.add_suffix(&bell_btn);
    Some(bell_btn)
}

/// Toggle body of a pass bell: flip the per-satellite subscription
/// (persisting only on real membership change — sibling mirroring
/// re-enters this handler; CR round 3 on PR #568), then mirror the
/// state across sibling rows by NORAD id (CR round 1 on PR #568).
fn on_pass_bell_toggled(
    b: &gtk4::ToggleButton,
    norad_id: u32,
    watched: &Rc<RefCell<std::collections::HashSet<u32>>>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    displayed: &std::rc::Weak<RefCell<Vec<DisplayedPass>>>,
) {
    use sidebar::satellites_panel::{norad_id_for_pass, save_watched_satellites};

    let active = b.is_active();
    {
        let mut set = watched.borrow_mut();
        // `HashSet::insert` / `HashSet::remove`
        // return whether membership actually
        // changed. Skip the config write when it
        // didn't — sibling-mirror re-enters this
        // handler for every other row of the
        // same satellite, and without the guard
        // every mirror would issue an identical
        // save_watched_satellites call. Per CR
        // round 3 on PR #568.
        let changed = if active {
            set.insert(norad_id)
        } else {
            set.remove(&norad_id)
        };
        if changed {
            save_watched_satellites(config, &set);
        }
    }
    // Mirror across sibling rows. `set_active`
    // is a no-op when the state already matches,
    // so the recursion terminates after one
    // round-trip per sibling. The pointer
    // compare keeps us from re-entering THIS
    // button's own handler. If the displayed
    // Vec has already been dropped (window
    // teardown), the upgrade fails and we
    // simply skip mirroring — the watched-set
    // write above is the only persistent
    // effect that matters at that point.
    //
    // Match siblings by NORAD id, not display
    // name: the watched set is keyed by id, and
    // any future catalog drift where two entries
    // share a label (alternate names, alias
    // entries) would otherwise toggle the wrong
    // satellite's bells. Per CR round 1 on PR
    // #568.
    let Some(displayed) = displayed.upgrade() else {
        return;
    };
    for entry in displayed.borrow().iter() {
        if norad_id_for_pass(&entry.pass) == Some(norad_id)
            && let Some(other) = &entry.bell_btn
            && other.as_ptr() != b.as_ptr()
            && other.is_active() != active
        {
            other.set_active(active);
        }
    }
}

fn build_pass_row(
    pass: &sdr_sat::Pass,
    now: jiff::Timestamp,
    tune: &Rc<TuneFn>,
    catalog: &sdr_sat::SatelliteCatalog,
) -> adw::ActionRow {
    use sidebar::satellites_panel::{format_pass_title, pass_subtitle_in_catalog};

    let row = adw::ActionRow::builder()
        .title(format_pass_title(pass, now))
        .subtitle(pass_subtitle_in_catalog(pass, catalog))
        .build();
    attach_pass_play_button(&row, pass, tune, catalog);
    row
}

/// Per-row play button — one-click tune to the satellite's downlink
/// with the right demod / BW. Skipped when the satellite isn't in the
/// catalog (impossible in practice but the lookup type is `Option`,
/// so we fail closed — no button rather than a button that does
/// nothing). The 4th tuple element (`Option<ImagingProtocol>`) is
/// ignored — manual tune is user-initiated and works on any catalog
/// entry; only the auto-record path filters on `Some(protocol)`.
fn attach_pass_play_button(
    row: &adw::ActionRow,
    pass: &sdr_sat::Pass,
    tune: &Rc<TuneFn>,
    catalog: &sdr_sat::SatelliteCatalog,
) {
    use sidebar::satellites_panel::{format_downlink_mhz, tune_target_in_catalog};

    let Some((freq_hz, mode, bw_hz, _protocol, _norad_id)) = tune_target_in_catalog(pass, catalog)
    else {
        return;
    };
    let play_btn = gtk4::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .tooltip_text(format!(
            "Tune to {} ({})",
            pass.satellite,
            format_downlink_mhz(freq_hz),
        ))
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    // Tooltips aren't read by screen readers — set the accessible
    // label too, matching the project rule for icon-only buttons.
    let a11y_label = format!("Tune to {} downlink", pass.satellite);
    play_btn.update_property(&[gtk4::accessible::Property::Label(a11y_label.as_str())]);
    let tune_for_click = Rc::clone(tune);
    play_btn.connect_clicked(move |_| {
        tune_for_click(freq_hz, mode, bw_hz);
    });
    row.add_suffix(&play_btn);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
