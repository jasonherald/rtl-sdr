//! WEFAX auto-catch wiring (epic #913, Task 6): connects the docked
//! panel's Decode switch + station combo to the pure `WefaxCatcher`
//! state machine, and drives it with a ~500 ms `glib` tick loop.
//! Mirrors `window::satellites::recorder` + `window::satellites::tick`'s
//! split between a pure state machine, an action interpreter, and a
//! GTK-timer driver.

use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

mod catcher;
mod handoff;
mod schedule;
#[cfg(test)]
mod tests;

use catcher::{WefaxDeps, interpret_wefax_action};
pub(super) use catcher::{finish_tune, on_connection_change};
pub(super) use handoff::{
    begin_satellite_pass, end_satellite_pass, on_source_stopped, original_tune, stale_update,
};

use crate::sidebar::SidebarPanels;
use crate::sidebar::satellites_panel::{load_station_lat_deg, load_station_lon_deg};
use crate::sidebar::wefax_catcher::{Action, CatcherState, SavedTune, StationChoice, TickCtx};
use crate::sidebar::wefax_panel::{ChannelRow, WefaxPanelHandles};
use crate::state::AppState;
use sdr_types::DemodMode;

use super::{TuneCtx, tune_to_target};

/// Channel bandwidth to mirror when tuning to a station picked from the
/// "Fax stations" list (#919). WEFAX's passband is locked
/// (`WefaxDemodulator`'s `bandwidth_locked` config in `sdr-radio`), so
/// this only matters for the UI mirror (bandwidth row + status bar) —
/// the DSP clamps any `SetBandwidth` to the demod's fixed min==max==
/// default range regardless. Matches `sdr-radio`'s private
/// `WEFAX_DEFAULT_BANDWIDTH`.
const WEFAX_TUNE_BANDWIDTH_HZ: f64 = 2_400.0;

/// Tick interval for the auto-catch driver (ms). Fast enough that a
/// user watching the status row sees the Scanning -> Signal found ->
/// Imaging cycle move promptly; cheap enough (a handful of float ops
/// plus a `Vec` build over a 4-station catalog) to run indefinitely
/// while enabled.
const WEFAX_TICK_INTERVAL_MS: u64 = 500;

/// Wire the WEFAX activity panel: stash its handles on `AppState`,
/// populate the station combo from the ground-station catalog, and
/// wire the Decode enable switch (scanner mutual-exclusion, tune
/// -snapshot, tick-driver spawn).
pub(super) fn connect_wefax_panel(
    panels: &SidebarPanels,
    state: &Rc<AppState>,
    tune_ctx: &TuneCtx,
    toast_overlay: &adw::ToastOverlay,
) {
    let handles = Rc::clone(&panels.wefax.handles);
    *state.wefax_panel_handles.borrow_mut() = Some(Rc::clone(&handles));

    populate_station_combo(&handles, state);

    let deps = Rc::new(WefaxDeps {
        tune: tune_ctx.clone(),
        parent_provider: build_parent_provider(panels),
        toast_overlay: toast_overlay.downgrade(),
    });

    populate_stations_group(&handles, &deps);
    connect_updates(&panels.wefax.widget, &handles, state, toast_overlay);

    let scan_deps = Rc::clone(&deps);
    let scanner = panels.scanner.master_switch.clone();
    handles.scan_now.connect_clicked(move |_| {
        on_scan_now(&scan_deps, scanner.is_active());
    });
    let scanner_switch = panels.scanner.master_switch.clone();
    let handles_for_switch = Rc::clone(&handles);
    handles
        .enable_switch
        .clone()
        .connect_active_notify(move |sw| {
            if handles_for_switch.suppress_switch_notify.get() {
                return;
            }
            on_enable_toggled(sw, &handles_for_switch, &scanner_switch, &deps);
        });
}

/// Manual reception and export also update the panel when auto-catch is off.
fn connect_updates(
    page: &adw::PreferencesPage,
    handles: &Rc<WefaxPanelHandles>,
    state: &Rc<AppState>,
    overlay: &adw::ToastOverlay,
) {
    handles.connect_history(&state.wefax_saves, overlay);
    schedule::refresh(state, jiff::Timestamp::now());
    let weak = Rc::downgrade(state);
    handles.station_row.connect_selected_notify(move |_| {
        if let Some(state) = weak.upgrade() {
            schedule::refresh(&state, jiff::Timestamp::now());
        }
    });
    let weak = Rc::downgrade(state);
    page.connect_map(move |_| {
        if let Some(state) = weak.upgrade() {
            refresh_panel(&state);
        }
    });
    let page = page.downgrade();
    let weak = Rc::downgrade(state);
    glib::timeout_add_seconds_local(1, move || {
        let (Some(page), Some(state)) = (page.upgrade(), weak.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        if page.is_mapped() {
            refresh_panel(&state);
        }
        glib::ControlFlow::Continue
    });
}

fn refresh_panel(state: &AppState) {
    schedule::refresh(state, jiff::Timestamp::now());
    if let Some(handles) = state.wefax_panel_handles.borrow().as_ref() {
        handles.captures.refresh(&state.wefax_image.handle());
    }
}

/// Parent-window resolver for [`Action::OpenViewer`]. Walks up the
/// widget tree from the WEFAX page; falls back to `None` if the
/// widget has been detached. Weak ref so this closure — captured by
/// the enable switch's signal handler for the app's lifetime — can't
/// keep the panel widget (and transitively the window) alive past
/// teardown. Mirrors `window::satellites::recorder`'s
/// `parent_provider_for_recorder`.
fn build_parent_provider(panels: &SidebarPanels) -> Rc<dyn Fn() -> Option<gtk4::Window>> {
    let widget_weak = panels.wefax.widget.downgrade();
    Rc::new(move || {
        widget_weak
            .upgrade()
            .and_then(|w| w.root())
            .and_then(|r| r.downcast::<gtk4::Window>().ok())
    })
}

/// Populate the station combo: "Auto (nearest)" first, then every
/// catalog station nearest-first with its distance, ranked from the
/// persisted ground-station coordinates at connect time. `idx == 0`
/// means [`StationChoice::Auto`]; `idx - 1` indexes `station_names`, the
/// ordered list captured HERE (not re-derived), so
/// [`current_station_choice`] can never desync from the displayed rows
/// even if the ground-station coordinates later change.
fn populate_station_combo(handles: &WefaxPanelHandles, state: &Rc<AppState>) {
    let lat = load_station_lat_deg(&state.config);
    let lon = load_station_lon_deg(&state.config);
    let ranked = sdr_sat::stations_by_distance(lat, lon);
    let mut labels: Vec<String> = vec!["Auto (nearest)".to_string()];
    labels.extend(
        ranked
            .iter()
            .map(|(s, km)| format!("{} ({km:.0} km)", s.name)),
    );
    // Capture the ordered station identities behind the rows (after the
    // row-0 "Auto" entry) so the selection resolves to a stable name.
    *handles.station_names.borrow_mut() = ranked.iter().map(|(s, _)| s.name).collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    handles
        .station_row
        .set_model(Some(&gtk4::StringList::new(&refs)));
    handles.station_row.set_selected(0);
}

/// Populate the "Fax stations" group: one activatable row per
/// station+channel from `sdr_sat::channels_by_distance`, nearest-first,
/// ranked from the persisted ground-station coordinates at connect
/// time (mirrors `populate_station_combo` — not re-derived on later
/// coordinate changes). Each row's `(station, freq_hz)` identity is
/// baked directly into its own `connect_activated` closure, so the
/// click handler never needs to re-rank or look the row up by index.
fn populate_stations_group(handles: &WefaxPanelHandles, deps: &Rc<WefaxDeps>) {
    let config = &deps.tune.state.config;
    let lat = load_station_lat_deg(config);
    let lon = load_station_lon_deg(config);
    for (station, channel, distance_km) in sdr_sat::channels_by_distance(lat, lon) {
        let freq_hz = channel.freq_hz;
        let row = adw::ActionRow::builder()
            .title(format!(
                "{station} — {}",
                sdr_sat::format_channel_khz(freq_hz)
            ))
            .activatable(true)
            .build();
        handles.stations_group.add(&row);
        let deps = Rc::clone(deps);
        row.connect_activated(move |_| tune_and_camp(&deps, station, freq_hz));
        handles.channels.borrow_mut().push(ChannelRow {
            station,
            channel,
            details: format!("{distance_km:.0} km · {} band", sdr_sat::band_hint(freq_hz)),
            widget: row,
        });
    }
}

/// A manual pick replaces the current rotation immediately.
fn tune_and_camp(deps: &WefaxDeps, station: &'static str, freq_hz: u64) {
    let state = &deps.tune.state;
    if state.satellite_owns_receiver() {
        return;
    }
    if state.wefax_enabled.get() && !state.wefax_catcher.borrow().is_cancelling() {
        // The manual tune supersedes the saved tune.
        handoff::disable(state);
    }
    interpret_wefax_action(deps, Action::ResetDecoder);
    tracing::info!(
        target: "wefax_station_picker",
        station,
        freq_hz,
        "STATION_ROW_TUNE"
    );
    tune_to_target(
        &deps.tune,
        freq_hz,
        DemodMode::Wefax,
        WEFAX_TUNE_BANDWIDTH_HZ,
        "WEFAX station picker",
    );
    schedule::refresh(state, jiff::Timestamp::now());
}

/// A one-pass search shares the normal receiver locks, tune snapshot and
/// timer. Its button doubles as Cancel while the continuous switch is off.
fn on_scan_now(deps: &Rc<WefaxDeps>, scanner_running: bool) {
    let state = &deps.tune.state;
    if state.satellite_owns_receiver() || state.stop_pending() {
        return;
    }
    if state.wefax_catcher.borrow().is_single_pass() {
        if let Some(request) = state.airspy_request.get()
            && state.wefax_catcher.borrow_mut().defer_cancel(request.id)
        {
            refresh_status_label(state);
        } else {
            cancel_scan(&deps.tune);
        }
        return;
    }
    let blocked = if state.wefax_enabled.get() {
        Some("Turn off auto-catch before scanning once")
    } else if !state.is_running.get() {
        Some("Start playback before scanning for a chart")
    } else if state.wefax_image.has_unsaved_chart()
        || (state.demod_mode.get() == DemodMode::Wefax
            && state.wefax_last_state.get() == sdr_dsp::wefax::WefaxState::Imaging)
    {
        Some("Wait for the current chart to finish")
    } else if state.acars_enabled.get() || state.acars_pending.get() {
        Some("Turn off ACARS before scanning for a chart")
    } else {
        handoff::enable(
            state,
            scanner_running,
            deps.tune.bandwidth_row.value(),
            deps.tune.spectrum_handle.vfo_offset_hz(),
        )
        .err()
    };
    if let Some(reason) = blocked {
        interpret_wefax_action(deps, Action::Toast(reason.into()));
        return;
    }
    state.wefax_catcher.borrow_mut().scan_once();
    tick_once(state, deps);
    if state.wefax_enabled.get() {
        spawn_wefax_tick(state, Rc::clone(deps));
    }
}

/// Called just after dispatch. A cancelled scan may still have moved the
/// receiver, so keep its fallback until the replacement Airspy tune commits.
pub(super) fn supersede_single_pass(state: &AppState) {
    if state.airspy_request.get().is_some() && state.wefax_catcher.borrow().is_cancelling() {
        return;
    }
    if state.wefax_catcher.borrow().is_single_pass() {
        handoff::disable(state);
    }
}

pub(super) fn manual_tune_accepted(ctx: &TuneCtx, id: u64, latest: crate::state::AirspyRequest) {
    let state = &ctx.state;
    if !state.wefax_catcher.borrow().accepts_override(id, latest.id) {
        return;
    }
    handoff::disable(state);
    // The recorder can already have queued its takeover behind this manual
    // request. Keep the pass on schedule and change only its return channel.
    // A still newer request carries its own ID for a possible rejection.
    if let Some(saved) = state.auto_recorder.borrow_mut().pending_return_tune_mut() {
        saved.airspy_request = state.airspy_request.get();
        saved.freq_hz = state.center_frequency.get();
        saved.vfo_offset_hz = latest.later_vfo_hz.unwrap_or(0.0);
        saved.mode = state.demod_mode.get();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bandwidth is a nonnegative, bounded spin row in Hz"
        )]
        {
            saved.bandwidth_hz = ctx.bandwidth_row.value().round() as u32;
        }
    }
}

pub(super) fn restore_after_manual_rejection(ctx: &TuneCtx) -> bool {
    let state = &ctx.state;
    let Some(moved) = state.wefax_catcher.borrow().pending_manual_restore() else {
        return false;
    };
    if !moved {
        // Both requests failed. The DSP reply already describes the
        // original channel, so let the normal rejection handler mirror it.
        handoff::disable(state);
        return false;
    }
    if state.satellite_owns_receiver() {
        state.wefax_catcher.borrow_mut().defer_restore();
    } else {
        cancel_scan(ctx);
    }
    true
}

fn cancel_scan(ctx: &TuneCtx) {
    if let Some(saved) = handoff::disable(&ctx.state) {
        ctx.state
            .send_dsp(crate::messages::UiToDsp::ResetWefaxDecoder);
        handoff::restore_tune(ctx, &saved);
    }
}

/// Disable immediately so no delayed restore can overwrite another tune.
fn on_enable_toggled(
    sw: &gtk4::Switch,
    handles: &WefaxPanelHandles,
    scanner_switch: &gtk4::Switch,
    deps: &Rc<WefaxDeps>,
) {
    let state = &deps.tune.state;
    if state.satellite_tune_pending() {
        return;
    }
    if !sw.is_active() {
        cancel_scan(&deps.tune);
        return;
    }
    if let Err(reason) = handoff::enable(
        state,
        scanner_switch.is_active(),
        deps.tune.bandwidth_row.value(),
        deps.tune.spectrum_handle.vfo_offset_hz(),
    ) {
        handles.suppress_switch_notify.set(true);
        sw.set_active(false);
        handles.suppress_switch_notify.set(false);
        interpret_wefax_action(deps, Action::Toast(reason.into()));
        return;
    }
    spawn_wefax_tick(state, Rc::clone(deps));
    refresh_status_label(state);
}

/// Install the ~500 ms tick loop. No-op (returns immediately) if a
/// loop is already armed — guards the enable switch being flipped
/// off and back on before the prior loop's final tick has
/// had a chance to run and disarm it.
fn spawn_wefax_tick(state: &Rc<AppState>, deps: Rc<WefaxDeps>) {
    if state.wefax_tick_armed.replace(true) {
        return;
    }
    let state = Rc::clone(state);
    glib::timeout_add_local(Duration::from_millis(WEFAX_TICK_INTERVAL_MS), move || {
        tick_once(&state, &deps);
        let idle = matches!(*state.wefax_catcher.borrow().state(), CatcherState::Idle);
        if !state.wefax_enabled.get() && idle {
            state.wefax_tick_armed.set(false);
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// One tick: build a [`TickCtx`] from cached DSP-event state + the
/// ground-station coordinates + the station combo's current
/// selection, advance the catcher, and interpret every action it
/// returns.
fn tick_once(state: &AppState, deps: &WefaxDeps) {
    let actions = next_actions(state);
    // The DSP resets the decoder only on success. Do not clear another
    // channel's chart or start the dwell before the live tune succeeds.
    if let [Action::ResetDecoder, Action::Tune(freq_hz)] = actions.as_slice()
        && state.wefax_catcher.borrow().is_single_pass()
    {
        let id = state.wefax_catcher.borrow_mut().begin_live_tune();
        state.send_dsp(crate::messages::UiToDsp::TryWefaxTune {
            id,
            freq_hz: *freq_hz,
        });
        refresh_status_label(state);
        return;
    }
    for action in actions {
        interpret_wefax_action(deps, action);
    }
    refresh_status_label(state);
}

fn next_actions(state: &AppState) -> Vec<Action> {
    if state.stop_pending() || state.satellite_owns_receiver() {
        return Vec::new();
    }
    let lat = load_station_lat_deg(&state.config);
    let lon = load_station_lon_deg(&state.config);
    let ctx = TickCtx {
        enabled: state.wefax_enabled.get(),
        choice: current_station_choice(state),
        user_lat: lat,
        user_lon: lon,
        now_min: now_min_utc(),
        wefax_state: state.wefax_last_state.get(),
        fax_present: state.wefax_present.get(),
        saved_tune: state.wefax_saved_tune.borrow().clone(),
    };
    let mut catcher = state.wefax_catcher.borrow_mut();
    let single = catcher.is_single_pass();
    let actions = catcher.tick(ctx);
    let finished = single && matches!(catcher.state(), CatcherState::Idle);
    drop(catcher);
    if finished {
        handoff::disable(state);
    }
    actions
}

/// Read the station combo's current selection: index 0 is
/// [`StationChoice::Auto`]; any other index pins the rotation to the
/// station identity captured in `station_names` when the model was
/// built. Resolving against the stored list — rather than a live
/// `stations_by_distance` recompute — keeps the selection aligned with
/// the displayed rows even if the ground-station coordinates change.
fn current_station_choice(state: &AppState) -> StationChoice {
    let Some(handles) = state.wefax_panel_handles.borrow().clone() else {
        return StationChoice::Auto;
    };
    let idx = handles.station_row.selected();
    if idx == 0 {
        return StationChoice::Auto;
    }
    let pos = (idx - 1) as usize;
    handles
        .station_names
        .borrow()
        .get(pos)
        .map_or(StationChoice::Auto, |&name| StationChoice::Pinned(name))
}

fn now_min_utc() -> u16 {
    sdr_sat::wefax_stations::minute_of_day(jiff::Timestamp::now())
}

/// Push a status string reflecting the catcher's current phase (and,
/// while `Imaging`, the decoder's own phase) into the panel's status
/// row. Called after every tick; also called from
/// `dsp_events::on_wefax_state` so a decoder-phase change between
/// ticks (e.g. `Imaging -> Stopped`) shows up immediately rather than
/// waiting up to [`WEFAX_TICK_INTERVAL_MS`].
fn refresh_status_label(state: &AppState) {
    let Some(handles) = state.wefax_panel_handles.borrow().clone() else {
        return;
    };
    let recording = state.satellite_owns_receiver();
    let single = state.wefax_catcher.borrow().is_single_pass();
    let cancelling = state.wefax_catcher.borrow().is_cancelling();
    handles.scan_now.set_label(if cancelling {
        "Cancelling…"
    } else if single {
        "Cancel scan"
    } else {
        "Scan now"
    });
    handles
        .scan_now
        .set_sensitive(!recording && !cancelling && (single || !state.wefax_enabled.get()));
    handles.station_row.set_sensitive(!single);
    handles.stations_group.set_sensitive(!recording);
    // A paused scan can still be cancelled during the pass.
    handles.enable_switch.set_sensitive(
        !single && !state.satellite_tune_pending() && (!recording || state.wefax_enabled.get()),
    );
    if recording && state.wefax_enabled.get() {
        handles
            .status_label
            .set_label("Paused — satellite recording");
        return;
    }
    let text = wefax_status_text(
        state.wefax_catcher.borrow().state(),
        state.wefax_last_state.get(),
    );
    handles.status_label.set_label(&text);
}

/// Render the catcher's phase (+ decoder phase while `Imaging`) as
/// the short status string the panel's "State" row shows.
pub(super) fn wefax_status_text(
    catcher: &CatcherState,
    decoder: sdr_core::messages::WefaxState,
) -> String {
    match catcher {
        CatcherState::Idle => "Idle".to_string(),
        CatcherState::Scanning {
            candidates, idx, ..
        } => candidates.get(*idx).map_or_else(
            || "Scanning".to_string(),
            |c| format!("Scanning — {} ({} Hz)", c.station, c.freq_hz),
        ),
        CatcherState::Locked { cand, .. } => {
            format!("Signal found — {} ({} Hz)", cand.station, cand.freq_hz)
        }
        CatcherState::Imaging { cand, .. } => {
            format!(
                "Imaging — {} ({} Hz) [{decoder:?}]",
                cand.station, cand.freq_hz
            )
        }
    }
}

/// Called from `dsp_events::on_wefax_state` to refresh the status
/// label the moment the decoder phase changes, without waiting for
/// the next tick. No-op if the panel handles aren't stashed yet or
/// auto-catch was never enabled this session (both benign — the
/// label already shows "Idle" from `build_wefax_panel`).
pub(super) fn on_decoder_state_changed(state: &AppState) {
    refresh_status_label(state);
}
