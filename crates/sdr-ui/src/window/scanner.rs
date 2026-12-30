//! Scanner panel wiring and scanner axis-lock UI state.

use gtk4::prelude::*;
use libadwaita::prelude::*;

use super::{AppState, Rc, SidebarPanels, UiToDsp, adw, glib, sidebar, spectrum};

mod range;

/// Toast display time (seconds) for scanner "force-disable" notices.
pub(super) const SCANNER_TOAST_TIMEOUT_SECS: u32 = 3;

/// Shared "kill the scanner on a manual tune" hook. Built once in
/// `build_window` and cloned into every manual-change handler
/// (frequency selector, demod dropdown, bandwidth row, bookmark
/// recall / preset selection). Calling [`Self::trigger`] is a
/// no-op when the scanner is already off, so wiring it into a
/// handler that fires during programmatic widget updates is
/// cheap and idempotent.
///
/// Holds `glib::WeakRef`s rather than owned widget clones —
/// each clone of this helper is captured by a signal handler
/// that lives on a widget in the window, so a strong ref chain
/// (handler → this helper → widget → handler) would keep the
/// window alive after teardown. Upgrade-or-early-return in
/// `trigger` handles the post-teardown case.
pub(super) struct ScannerForceDisable {
    pub(super) master_switch: glib::WeakRef<gtk4::Switch>,
    pub(super) toast_overlay: glib::WeakRef<adw::ToastOverlay>,
}

impl ScannerForceDisable {
    /// Force the scanner off and toast the user about why. No-op
    /// when the master switch has been dropped (post-teardown)
    /// or when the scanner is already off. Calls `set_active(false)`
    /// on the master switch — the switch's `connect_active_notify`
    /// handler dispatches `SetScannerEnabled(false)` to the
    /// engine, so no explicit DSP send is needed here.
    pub(super) fn trigger(&self, reason: &str) {
        let Some(master_switch) = self.master_switch.upgrade() else {
            return;
        };
        if !master_switch.is_active() {
            return;
        }
        master_switch.set_active(false);
        if let Some(overlay) = self.toast_overlay.upgrade() {
            let toast = adw::Toast::builder()
                .title(format!("Scanner stopped — {reason}"))
                .timeout(SCANNER_TOAST_TIMEOUT_SECS)
                .build();
            overlay.add_toast(toast);
        }
    }
}

/// Outcome of a [`refresh_scanner_axis_lock`] call. Lets the
/// bookmark-mutation caller (which has access to the scanner
/// sidebar widgets) keep `state.scanner_target`,
/// `active_channel_row`, and `lockout_row` in sync when a
/// refresh drops the previously-active channel from the
/// rotation — otherwise the sidebar would still show the old
/// channel name (and the lockout button stays visible) until
/// the next `ScannerActiveChannelChanged` event arrived. The
/// master-switch caller ignores the return because it engages
/// the lock from a clean slate (no prior active to drop). Per
/// `CodeRabbit` round 5 on PR #562.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScannerAxisRefreshOutcome {
    /// Lock state didn't change in a way the sidebar cares
    /// about: either the prior active channel still exists in
    /// the new set (highlight reinstated), or there was no
    /// prior active to begin with, or the lock was disengaged
    /// because the channel set went empty.
    Unchanged,
    /// The prior active channel is no longer in the refreshed
    /// scanner set (user disabled `scan_enabled` on it or
    /// deleted the bookmark mid-scan). Caller should clear the
    /// scanner-sidebar surfaces via
    /// `clear_scanner_active_channel_ui` so the displayed
    /// channel name + lockout-row visibility match the actual
    /// "scanner on, no active channel" state.
    ActiveChannelDropped,
}

/// Recompute the scanner X-axis envelope from the live
/// bookmark list and refresh the spectrum's lock + Display
/// panel status row. Called from both the scanner master-
/// switch handler (when the user flips it on) AND the bookmark
/// mutation callback (when the user toggles `scan_enabled` /
/// deletes / adds a bookmark mid-scan, which can shift the
/// envelope without the master switch moving). Without the
/// second call site, scan-list edits silently let the lock
/// stay pinned to a stale range until the user flips the
/// master switch off-and-on. Per #516 smoke feedback.
///
/// Returns [`ScannerAxisRefreshOutcome::ActiveChannelDropped`]
/// when the previously-active channel got removed from the new
/// scanner set (so the caller can clear its sidebar surfaces).
pub(super) fn refresh_scanner_axis_lock(
    bookmarks: &[sidebar::navigation_panel::Bookmark],
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    spectrum_handle: &spectrum::SpectrumHandle,
    status_row: &adw::ActionRow,
    target: Option<&crate::state::ScannerTarget>,
) -> ScannerAxisRefreshOutcome {
    let default_dwell_ms = sidebar::scanner_panel::load_default_dwell_ms(config);
    let default_hang_ms = sidebar::scanner_panel::load_default_hang_ms(config);
    let channels = sidebar::navigation_panel::project_scanner_channels(
        bookmarks,
        default_dwell_ms,
        default_hang_ms,
    );
    if let Some((min_hz, max_hz)) = sidebar::navigation_panel::scanner_channel_envelope(&channels) {
        // Snapshot the active-channel context BEFORE
        // `enter_scanner_mode` resets it to `None`. Without
        // this, a mid-scan bookmark mutation (the user toggles
        // a `scan_enabled` flag while a channel is being
        // sampled) would briefly clear the FFT highlight band
        // and waterfall projection until the next
        // `ScannerActiveChannelChanged` event arrived — a
        // visually jarring blink during live editing. Per
        // `CodeRabbit` round 2 on PR #562.
        spectrum_handle.enter_scanner_mode(min_hz, max_hz);
        // Reapply only if the previously-active channel is still in
        // the refreshed scanner set. Match by `ChannelKey` (name +
        // integer frequency) — the stable identity the lockout and
        // active-channel tracking already use — instead of the old
        // float `(frequency, bandwidth)` compare: a bookmark save
        // can legitimately change the bandwidth of the still-active
        // channel, and the refreshed value should be reapplied, not
        // treated as a drop. Return `ActiveChannelDropped` only
        // when the key is absent (user disabled or deleted the
        // active bookmark). Per CR round 1 on PR #844.
        let outcome = if let Some(target) = target {
            if let Some(ch) = channels.iter().find(|ch| ch.key == *target.key()) {
                if let Some(key) = target.tuned_key() {
                    #[allow(clippy::cast_precision_loss)]
                    spectrum_handle
                        .set_scanner_active_channel(key.frequency_hz as f64, ch.bandwidth);
                }
                ScannerAxisRefreshOutcome::Unchanged
            } else {
                // Leave `active_channel_*` cleared by
                // `enter_scanner_mode` above (matches the
                // "scanner on, no active channel" state) AND
                // tell the caller the active was dropped, so
                // the sidebar widgets get cleared in the same
                // tick instead of waiting for the next DSP
                // `ScannerActiveChannelChanged` event.
                ScannerAxisRefreshOutcome::ActiveChannelDropped
            }
        } else {
            ScannerAxisRefreshOutcome::Unchanged
        };
        update_scanner_axis_status_row(status_row, Some((min_hz, max_hz)));
        outcome
    } else {
        // No channels left in the scanner set. The lock
        // disengages, so the sidebar's active-channel surfaces
        // also belong cleared — but `clear_scanner_active_channel_ui`
        // already runs on the engine-side `ScannerEmptyRotation`
        // event that this code path implies. Reporting
        // `Unchanged` here keeps the bookmark-mutation
        // callback from double-clearing.
        spectrum_handle.exit_scanner_mode();
        update_scanner_axis_status_row(status_row, None);
        ScannerAxisRefreshOutcome::Unchanged
    }
}

/// Sync the Display panel's read-only "Scanner axis" status row
/// to match the current scanner-axis-lock state. Called from
/// every site that engages / disengages the lock — the master
/// switch handler in `connect_scanner_panel`, plus the DSP
/// scanner-stop fan-out (`ScannerEmptyRotation`,
/// `ScannerMutexStopped`) so the row tracks the actual lock
/// state instead of just the master switch position. Per issue
/// #516.
pub(super) fn update_scanner_axis_status_row(row: &adw::ActionRow, range_hz: Option<(f64, f64)>) {
    if let Some((min_hz, max_hz)) = range_hz {
        let subtitle = format!(
            "{} – {}",
            spectrum::frequency_axis::format_frequency(min_hz),
            spectrum::frequency_axis::format_frequency(max_hz),
        );
        row.set_subtitle(&subtitle);
        row.set_visible(true);
    } else {
        row.set_subtitle("");
        row.set_visible(false);
    }
}

/// Clear the scanner's active-channel UI surfaces back to the
/// idle look: empty cache, placeholder label, hidden lockout
/// button. Shared between the four events that mean "scanner
/// isn't parked on a channel anymore":
///   - `ScannerActiveChannelChanged { key: None }` (explicit
///     idle edge)
///   - `ScannerEmptyRotation` (rotation exhausted)
///   - `ScannerMutexStopped::ScannerStoppedFor{Recording,Transcription}`
///     (mutex fired)
///
/// Without the helper, those stop paths would depend on the
/// engine sending a separate `ActiveChannelChanged { key: None }`
/// event in the same tick — which it does today, but relying on
/// that ordering across four sites was brittle.
pub(super) fn clear_scanner_active_channel_ui(
    scanner_panel: &sidebar::scanner_panel::ScannerPanel,
    state: &AppState,
) {
    clear_scanner_rows(
        &scanner_panel.active_channel_row,
        &scanner_panel.lockout_row,
        state,
    );
}

fn clear_scanner_rows(active: &adw::ActionRow, lockout: &adw::ActionRow, state: &AppState) {
    *state.scanner_target.borrow_mut() = None;
    active.set_subtitle(sidebar::scanner_panel::ACTIVE_CHANNEL_PLACEHOLDER);
    lockout.set_visible(false);
}

/// Connect scanner panel controls to DSP commands.
///
/// Wiring:
/// - master switch → `UiToDsp::SetScannerEnabled`
/// - default dwell / hang sliders → persist to `ConfigManager`
///   and re-project the bookmark list into
///   `UiToDsp::UpdateScannerChannels` so a running scanner picks
///   up the new per-channel dwell/hang on its next tick.
pub(super) fn connect_scanner_panel(
    panels: &SidebarPanels,
    state: &Rc<AppState>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    spectrum_handle: &Rc<spectrum::SpectrumHandle>,
    toast_overlay: &adw::ToastOverlay,
) {
    let scanner = &panels.scanner;

    wire_modes(scanner, config);
    state.range_search.attach(toast_overlay);
    range::connect(panels, state, spectrum_handle, toast_overlay);
    wire_scanner_master_switch(
        panels,
        state,
        config,
        spectrum_handle,
        scanner,
        toast_overlay,
    );
    wire_scanner_lockout_button(state, scanner);
    wire_scanner_timing_rows(panels, state, config, scanner);
}

/// Refuse scanner starts during a satellite handoff or WEFAX auto-catch:
/// revert the switch and toast the user. Mirrors the other half of the
/// mutex already enforced in `window::wefax::on_enable_toggled` (which
/// refuses WEFAX-enable while the scanner is active) — that check alone
/// left this direction unguarded, letting the scanner and WEFAX both
/// drive the VFO at once. Per the final whole-branch review on #913.
///
/// Returns `true` when it refused (caller must return without
/// dispatching `SetScannerEnabled` or touching the axis lock). The
/// `suppress` guard is set around the programmatic `set_active(false)`
/// so the resulting re-entrant `notify::active` is a no-op instead of
/// recursing into a spurious disable dispatch — same idiom as
/// `WefaxPanelHandles::suppress_switch_notify`.
fn refuse_conflicting_scanner_start(
    sw: &gtk4::Switch,
    state: &AppState,
    toast_overlay: &adw::ToastOverlay,
    suppress: &Rc<std::cell::Cell<bool>>,
) -> bool {
    let reason = if state.satellite_blocks_tuning() {
        "Scanner is unavailable while a satellite pass has the receiver"
    } else if state.wefax_enabled.get() {
        "Scanner is unavailable while WEFAX auto-catch is running"
    } else {
        return false;
    };
    suppress.set(true);
    sw.set_active(false);
    suppress.set(false);
    let toast = adw::Toast::builder()
        .title(reason)
        .timeout(SCANNER_TOAST_TIMEOUT_SECS)
        .build();
    toast_overlay.add_toast(toast);
    true
}

const MODE_CLUSTER: u32 = 1;
const MODE_KEY: &str = "scanner_cluster";
const PRIORITY_KEY: &str = "scanner_cluster_priority_interruption";

fn wire_modes(
    panel: &sidebar::scanner_panel::ScannerPanel,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
) {
    let read = |key: &str| {
        config.read(|v| {
            v.get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        })
    };
    let cluster = read(MODE_KEY);
    panel.mode_row.set_selected(u32::from(cluster));
    panel.priority_row.set_visible(cluster);
    panel.priority_row.set_active(read(PRIORITY_KEY));
    let cfg = std::sync::Arc::clone(config);
    let priority = panel.priority_row.clone();
    panel.mode_row.connect_selected_notify(move |row| {
        let cluster = row.selected() == MODE_CLUSTER;
        priority.set_visible(cluster);
        if row.selected() != sidebar::scanner_panel::MODE_RANGE {
            cfg.write(|v| v[MODE_KEY] = cluster.into());
        }
    });
    let cfg = std::sync::Arc::clone(config);
    panel.priority_row.connect_active_notify(move |row| {
        cfg.write(|v| v[PRIORITY_KEY] = row.is_active().into());
    });
}

struct ModeControls {
    active: adw::ActionRow,
    lockout: adw::ActionRow,
    mode: adw::ComboRow,
    priority: adw::SwitchRow,
    window: adw::ActionRow,
    status: adw::ActionRow,
}

impl ModeControls {
    fn from_panel(panel: &sidebar::scanner_panel::ScannerPanel) -> Self {
        Self {
            active: panel.active_channel_row.clone(),
            lockout: panel.lockout_row.clone(),
            mode: panel.mode_row.clone(),
            priority: panel.priority_row.clone(),
            window: panel.window_row.clone(),
            status: panel.state_row.clone(),
        }
    }

    fn dispatch(&self, state: &AppState, enabled: bool) {
        self.mode.set_sensitive(!enabled);
        self.priority.set_sensitive(!enabled);
        self.window.set_visible(false);
        if enabled && self.mode.selected() == MODE_CLUSTER {
            self.status.set_subtitle("Planning windows…");
            state.send_dsp(UiToDsp::StartBookmarkCluster {
                source_id: state.source_id.get(),
                priority_interruption: self.priority.is_active(),
            });
        } else {
            state.send_dsp(UiToDsp::SetScannerEnabled(enabled));
        }
        if !enabled {
            clear_scanner_rows(&self.active, &self.lockout, state);
            self.status.set_subtitle("Off");
        }
    }
}

/// Master switch -> `SetScannerEnabled` (notify-driven so F8 / force-disable / DSP syncs all fire it).
/// Split out per the 50-NLOC gate (#817).
fn wire_scanner_master_switch(
    panels: &SidebarPanels,
    state: &Rc<AppState>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    spectrum_handle: &Rc<spectrum::SpectrumHandle>,
    scanner: &sidebar::scanner_panel::ScannerPanel,
    toast_overlay: &adw::ToastOverlay,
) {
    // The switch is shared by F8, manual handoffs and DSP-origin stops.
    let controls = ModeControls::from_panel(scanner);
    let state_switch = Rc::clone(state);
    let bookmarks_for_switch = Rc::clone(&panels.bookmarks);
    let config_for_switch = std::sync::Arc::clone(config);
    let spectrum_for_switch = Rc::clone(spectrum_handle);
    let display_axis_row = panels.display.scanner_axis_row.clone();
    let toast_overlay_switch = toast_overlay.clone();

    let suppress_wefax_conflict = Rc::new(std::cell::Cell::new(false));
    scanner.master_switch.connect_active_notify(move |sw| {
        if suppress_wefax_conflict.get()
            || controls.mode.selected() == sidebar::scanner_panel::MODE_RANGE
        {
            return;
        }
        let enabled = sw.is_active();
        if enabled
            && refuse_conflicting_scanner_start(
                sw,
                &state_switch,
                &toast_overlay_switch,
                &suppress_wefax_conflict,
            )
        {
            return;
        }
        controls.dispatch(&state_switch, enabled);
        if enabled {
            // Compute envelope from the LIVE bookmark list so
            // mid-scan scan-flag toggles + adds/deletes pick up
            // on the next master-switch flip. The same helper
            // also fires from the bookmark mutation callback to
            // refresh while the scanner is already running.
            // Outcome is irrelevant here: this enable path
            // engages the lock from a clean slate (no prior
            // active to drop), so `ActiveChannelDropped` can't
            // fire. Per issue #516.
            let _ = refresh_scanner_axis_lock(
                &bookmarks_for_switch.bookmarks.borrow(),
                &config_for_switch,
                &spectrum_for_switch,
                &display_axis_row,
                None,
            );
        } else {
            // GTK retires this scan immediately. Its queued idle event
            // could otherwise clear the next scan after a quick restart.
            spectrum_for_switch.exit_scanner_mode();
            update_scanner_axis_status_row(&display_axis_row, None);
        }
    });
}

/// Lockout button -> LockoutScannerChannel(active key).
/// Split out per the 50-NLOC gate (#817).
fn wire_scanner_lockout_button(
    state: &Rc<AppState>,
    scanner: &sidebar::scanner_panel::ScannerPanel,
) {
    // Lockout follows the scanner target, including a rejected hop.
    // The button is hidden whenever that key is `None` (same
    // handler), so a click here is guaranteed to have a key —
    // but we check and early-return defensively in case a click
    // races a state change.
    let state_lockout = Rc::clone(state);
    scanner.lockout_button.connect_clicked(move |_| {
        let Some(key) = state_lockout
            .scanner_target
            .borrow()
            .as_ref()
            .map(|target| target.key().clone())
        else {
            tracing::debug!("lockout clicked with no active key — no-op");
            return;
        };
        state_lockout.send_dsp(UiToDsp::LockoutScannerChannel(key));
    });
}

// Restore persisted slider values BEFORE wiring the notify
// handlers (`wire_scanner_timing_rows` body order). `set_value` on a
// SpinRow fires `value-changed`, so if we wired first and restored
// after we'd trigger a spurious `save_default_*_ms` +
// `project_and_push_scanner_channels` during window construction —
// plus `build_window` re-seeds the scanner right after
// `connect_sidebar_panels` returns, which would pile on a second
// redundant dispatch per slider.
/// Dwell / hang rows with persisted seeds.
/// Split out per the 50-NLOC gate (#817).
fn wire_scanner_timing_rows(
    panels: &SidebarPanels,
    state: &Rc<AppState>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
    scanner: &sidebar::scanner_panel::ScannerPanel,
) {
    let dwell_ms = sidebar::scanner_panel::load_default_dwell_ms(config);
    scanner.default_dwell_row.set_value(f64::from(dwell_ms));
    let hang_ms = sidebar::scanner_panel::load_default_hang_ms(config);
    scanner.default_hang_row.set_value(f64::from(hang_ms));

    // Default dwell slider: persist on every value change, then
    // re-project the bookmark list so `ScannerChannel::dwell_ms`
    // picks up the new default on channels without an override.
    let config_dwell = std::sync::Arc::clone(config);
    let bookmarks_dwell = Rc::clone(&panels.bookmarks);
    let state_dwell = Rc::clone(state);
    let config_dwell_project = std::sync::Arc::clone(config);
    scanner.default_dwell_row.connect_value_notify(move |row| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ms = row.value() as u32;
        sidebar::scanner_panel::save_default_dwell_ms(&config_dwell, ms);
        sidebar::navigation_panel::project_and_push_scanner_channels(
            &bookmarks_dwell.bookmarks.borrow(),
            &state_dwell,
            &config_dwell_project,
        );
    });

    // Default hang slider: same pattern as dwell.
    let config_hang = std::sync::Arc::clone(config);
    let bookmarks_hang = Rc::clone(&panels.bookmarks);
    let state_hang = Rc::clone(state);
    let config_hang_project = std::sync::Arc::clone(config);
    scanner.default_hang_row.connect_value_notify(move |row| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ms = row.value() as u32;
        sidebar::scanner_panel::save_default_hang_ms(&config_hang, ms);
        sidebar::navigation_panel::project_and_push_scanner_channels(
            &bookmarks_hang.bookmarks.borrow(),
            &state_hang,
            &config_hang_project,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Display panel's scanner axis row writes a range above 1 GHz in
    /// megahertz, as the spectrum's grid does (#1216).
    #[gtk4::test]
    #[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
    fn the_axis_row_writes_a_range_above_one_gigahertz_in_megahertz() {
        /// A range of 800 kHz, which gigahertz text showed as one value.
        const RANGE_HZ: (f64, f64) = (1_089_600_000.0, 1_090_400_000.0);
        adw::init().expect("libadwaita starts on the test display");
        let row = adw::ActionRow::new();

        update_scanner_axis_status_row(&row, Some(RANGE_HZ));

        assert_eq!(
            row.subtitle().as_deref(),
            Some("1089.600 MHz – 1090.400 MHz")
        );
        assert!(row.is_visible());
    }
}
