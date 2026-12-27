//! Application state shared across GTK closures.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc;

use sdr_acars::{AcarsMessage, ChannelStats};
use sdr_core::acars_airband_lock::PreLockSnapshot;
use sdr_types::DemodMode;

use crate::messages::UiToDsp;

mod scanner;
pub(crate) use scanner::{ScannerHandoff, ScannerStop};

/// Default center frequency in Hz (100 MHz — FM broadcast band).
const DEFAULT_CENTER_FREQUENCY_HZ: f64 = 100_000_000.0;

// Discriminant constants for `last_rtl_tcp_state_disc`. Matches
// the variant ordering of `sdr_types::RtlTcpConnectionState` —
// not a wire contract (we never serialize these), just a stable
// `u8` representation so `Cell::set` works across the enum's
// non-Copy variants. Per #396.
pub const RTL_TCP_STATE_DISC_DISCONNECTED: u8 = 0;
pub const RTL_TCP_STATE_DISC_CONNECTING: u8 = 1;
pub const RTL_TCP_STATE_DISC_CONNECTED: u8 = 2;
pub const RTL_TCP_STATE_DISC_RETRYING: u8 = 3;
pub const RTL_TCP_STATE_DISC_FAILED: u8 = 4;
pub const RTL_TCP_STATE_DISC_CONTROLLER_BUSY: u8 = 5;
pub const RTL_TCP_STATE_DISC_AUTH_REQUIRED: u8 = 6;
pub const RTL_TCP_STATE_DISC_AUTH_FAILED: u8 = 7;

/// Project an `RtlTcpConnectionState` to its `u8` discriminant
/// for use in the edge-detection path. Kept as a free function
/// so callers don't have to reach into the enum's internal
/// representation. Per #396.
pub fn rtl_tcp_state_discriminant(state: &sdr_types::RtlTcpConnectionState) -> u8 {
    match state {
        sdr_types::RtlTcpConnectionState::Disconnected => RTL_TCP_STATE_DISC_DISCONNECTED,
        sdr_types::RtlTcpConnectionState::Connecting => RTL_TCP_STATE_DISC_CONNECTING,
        sdr_types::RtlTcpConnectionState::Connected { .. } => RTL_TCP_STATE_DISC_CONNECTED,
        sdr_types::RtlTcpConnectionState::Retrying { .. } => RTL_TCP_STATE_DISC_RETRYING,
        sdr_types::RtlTcpConnectionState::Failed { .. } => RTL_TCP_STATE_DISC_FAILED,
        sdr_types::RtlTcpConnectionState::ControllerBusy => RTL_TCP_STATE_DISC_CONTROLLER_BUSY,
        sdr_types::RtlTcpConnectionState::AuthRequired => RTL_TCP_STATE_DISC_AUTH_REQUIRED,
        sdr_types::RtlTcpConnectionState::AuthFailed => RTL_TCP_STATE_DISC_AUTH_FAILED,
    }
}

/// Each pass gets a distinct queue. Late callbacks retain the old queue
/// without ever draining images from the next pass.
pub(crate) type SstvFrames = Rc<RefCell<Vec<sdr_radio::sstv_image::CompletedSstvImage>>>;

/// A retry batch of SSTV images that failed to fully export at LOS,
/// keyed by the pass directory they were originally destined for so
/// the next save attempt writes them back to the correct
/// `sstv-iss-{ts}` folder. Per CR round 6 #21 on PR #599.
#[derive(Debug, Clone)]
pub struct PendingSstvExport {
    /// Original per-pass directory (e.g.
    /// `~/sdr-recordings/sstv-iss-2026-05-02-201234/`). The retry
    /// writes images here so all of a pass's images stay
    /// co-located even when the first save attempt failed.
    pub dir: PathBuf,
    /// First image's filename index within `dir`. The retry
    /// writes `img{start_index}.png`, `img{start_index+1}.png`, …
    /// so a late-tail retry for a pass that already saved
    /// `img0.png` … `img11.png` doesn't clobber those when it
    /// flushes images 12 onward. Per CR round 8 #27 on PR #599.
    pub start_index: usize,
    /// Images to retry. Order is preserved so retried filenames
    /// match what the original save would have written.
    pub images: Vec<sdr_radio::sstv_image::CompletedSstvImage>,
}

/// Lockout follows the scanner's target even if tuning failed. Only a
/// successful tune may restore a spectrum highlight on a bookmark edit.
#[derive(Clone)]
pub(crate) enum ScannerTarget {
    Tuned(sdr_scanner::ChannelKey),
    Rejected(sdr_scanner::ChannelKey),
}

impl ScannerTarget {
    pub(crate) fn key(&self) -> &sdr_scanner::ChannelKey {
        match self {
            Self::Tuned(key) | Self::Rejected(key) => key,
        }
    }

    pub(crate) fn tuned_key(&self) -> Option<&sdr_scanner::ChannelKey> {
        match self {
            Self::Tuned(key) => Some(key),
            Self::Rejected(_) => None,
        }
    }
}

/// Copied into each return tune at acquisition. A later VFO gesture,
/// including an explicit reset to zero, takes precedence over the offset
/// the DSP held when it processed the earlier center request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AirspyRequest {
    pub(crate) id: u64,
    pub(crate) later_vfo_hz: Option<f64>,
}

impl AirspyRequest {
    pub(crate) fn restored_offset(self, id: u64, previous: f64) -> Option<f64> {
        (self.id == id).then_some(self.later_vfo_hz.unwrap_or(previous))
    }
}

/// The menu model and its asynchronous source and edit replies.
#[derive(Default)]
pub(crate) struct RateSelector {
    pub table: RefCell<Vec<f64>>,
    pub refreshing: Cell<bool>,
    pub airspy_placeholder: Cell<bool>,
    pub edit_id: Cell<crate::messages::RateEditId>,
    pub pending_hz: Cell<Option<f64>>,
    pub last_reply: Cell<crate::messages::RateEditId>,
}

/// Only Airspy gain edits need a controller acknowledgement.
#[derive(Default)]
pub(crate) struct GainSelector {
    pub airspy: Cell<bool>,
    pub reopen_required: Cell<bool>,
    pub refreshing: Cell<bool>,
    pub edit_id: Cell<crate::messages::GainEditId>,
    pub last_reply: Cell<crate::messages::GainEditId>,
}

/// Shared application state, designed for single-threaded GTK main loop access.
///
/// Wrap in `Rc<AppState>` and clone into GTK closures.
pub struct AppState {
    /// Whether the DSP pipeline is currently running.
    pub is_running: Cell<bool>,
    /// While waiting for `SourceStopped`, retain the latest play-button
    /// intent. Start can only be sent after the old tune is restored.
    play_after_stop: Cell<Option<bool>>,
    /// Current center frequency in Hz.
    pub center_frequency: Cell<f64>,
    /// Identify the most recent optimistic tune even across same-Hz retries.
    tune_id: Cell<u64>,
    /// The DSP carries the center across receiver switches. Remember the
    /// source at dispatch so switching cannot hide an earlier refusal.
    pub(crate) airspy_request: Cell<Option<AirspyRequest>>,
    /// VFO baseline for Doppler and WEFAX. Requests update it immediately
    /// and receiver replies reconcile resets, clamps and refused tunes.
    pub last_dispatched_vfo_offset_hz: Cell<f64>,
    /// Explicit center and offset requests share the same FIFO. Each gets
    /// one applied-offset reply, including unchanged and refused commands.
    vfo_replies_pending: Cell<usize>,
    /// A correction outside the passband can differ from the applied
    /// offset. Avoid resending the same unreachable target every tick.
    pub(crate) last_doppler_target_hz: Cell<Option<f64>>,
    /// A confirmed scanner tune ends the current satellite pass without
    /// restoring the old reference offset onto the new channel.
    pub(crate) doppler_tracker: RefCell<crate::doppler_tracker::DopplerTracker>,
    /// Suspend both Doppler timers from scan request through scan stop.
    pub(crate) doppler_paused_for_scanner: Cell<bool>,
    /// Current demodulation mode.
    pub demod_mode: Cell<DemodMode>,
    pub(crate) source_id: Cell<crate::messages::SourceSelectionId>,
    pub(crate) gain: GainSelector,
    pub(crate) rates: RateSelector,
    /// Sender for dispatching commands to the DSP thread.
    pub ui_tx: mpsc::Sender<UiToDsp>,
    /// Re-entrancy guard for programmatic `bandwidth_row.set_value`
    /// calls from the `DspToUi::BandwidthChanged` handler. Toggled
    /// true before the `set_value`, cleared after, and checked in
    /// the spin row's `connect_value_notify` handler — prevents a DSP-
    /// originated bandwidth update (e.g. from a VFO drag) from
    /// bouncing back as a redundant `UiToDsp::SetBandwidth` dispatch
    /// which would in turn re-emit `BandwidthChanged` and waste a
    /// round trip per UI reflection.
    pub suppress_bandwidth_notify: Cell<bool>,
    /// A real quit has begun. Ignore repeated quits and queued status
    /// updates while a receiver warning is awaiting acknowledgement.
    pub quitting: Cell<bool>,
    /// Only a controller acknowledgement may arm the bias switch.
    pub bias_status: Cell<Option<crate::messages::BiasTeeStatus>>,
    /// Suppress selection notifications while rebuilding the USB list.
    pub suppress_airspy_unit_notify: Cell<bool>,
    /// Mirror of `suppress_bandwidth_notify` for the demod dropdown.
    /// Set true when we're programmatically changing the selected
    /// demod mode (e.g. the scanner `ScannerActiveChannelChanged`
    /// fan-out) so the dropdown's `connect_selected_notify` doesn't
    /// bounce a `UiToDsp::SetDemodMode` command back to DSP and
    /// accidentally tear down the scanner-driven retune the UI is
    /// only trying to reflect.
    pub suppress_demod_notify: Cell<bool>,
    /// The scanner target for lockout and spectrum refresh, if any.
    pub(crate) scanner_target: RefCell<Option<ScannerTarget>>,
    pub(crate) scanner_handoff: ScannerHandoff,
    /// Gate widgets mirrored from DSP state must never send a new command.
    pub(crate) suppress_gate_notify: Cell<bool>,
    /// Channel hop buffered for lazy emission of a transcript
    /// channel-marker (#517). Written by the
    /// `DspToUi::ScannerActiveChannelChanged` handler when the
    /// scanner switches to a non-idle channel; consumed by the
    /// `TranscriptionEvent::Text` handler when the next
    /// transcribed text arrives. The lazy approach skips marker
    /// emission entirely when (a) transcription is OFF (no
    /// `TranscriptionEvent::Text` ever fires, so the buffered
    /// hop stays unconsumed), and (b) the scanner hops past a
    /// channel without producing any audio (the next channel
    /// overwrites the buffered hop before it's consumed).
    /// Squashes runs of empty-channel hops to a single marker
    /// at the next channel that actually produces text.
    ///
    /// Stored as `(switched_at, channel_name)` so the marker
    /// renders the actual hop time rather than render time —
    /// otherwise a busy transcription backend with seconds of
    /// buffered audio would stamp markers with a clock that
    /// drifts past the real channel switch. Per `CodeRabbit`
    /// round 1 on PR #558.
    pub pending_channel_marker: RefCell<Option<(jiff::Timestamp, String)>>,
    /// Last converter row value, including any edit awaiting DSP acceptance.
    pub(crate) converter_offset_mhz: Cell<f64>,
    /// The DSP returns one confirmation per edit in FIFO order, even if
    /// an edit is rejected or a previous value is requested again.
    pub(crate) converter_edits_pending: Cell<usize>,
    /// Previous `rtl_tcp` connection state discriminant, used to
    /// detect edge transitions into terminal role-denial states
    /// (`ControllerBusy`, `AuthRequired`, `AuthFailed`). The toast
    /// UX only wants to fire ONCE per entry into each state, not
    /// on every poll tick that re-publishes the same state. `u8`
    /// discriminant instead of the full enum so `Cell::set` works
    /// (the full enum carries `String` fields that defeat Copy).
    /// Per issue #396.
    pub last_rtl_tcp_state_disc: Cell<u8>,
    /// Host:port string for the currently-selected `rtl_tcp`
    /// server, kept in lockstep with the UI's `hostname_row` +
    /// `port_row`. Captured on every successful `AuthRequired` /
    /// `AuthFailed` transition so a subsequent successful
    /// `Connected` can save the user-entered key to the right
    /// per-server keyring entry. Empty string when no server is
    /// selected. Per issue #396.
    pub rtl_tcp_active_server: RefCell<String>,
    /// `true` while `apply_rtl_tcp_connect` (or the matching
    /// startup hydration in `connect_rtl_tcp_discovery`) is
    /// programmatically rewriting the shared
    /// `hostname_row` / `port_row` / `protocol_row` triple to
    /// point at an RTL-TCP server. The change-notify handlers
    /// for those rows always dispatch `SetNetworkConfig` (so the
    /// running session re-points), but they MUST NOT persist the
    /// values to `KEY_SOURCE_NETWORK_*` while this flag is set —
    /// the user's independent raw-network selection lives in
    /// those keys and would otherwise be silently overwritten by
    /// every RTL-TCP hydration. Per `CodeRabbit` round 1 on PR
    /// #558.
    pub rtl_tcp_hydration_in_progress: std::cell::Cell<bool>,
    /// Optional APT preview. Closing this window releases its Cairo surface
    /// without changing the recorder's active image.
    pub apt_viewer: RefCell<Option<crate::apt_viewer::AptImageView>>,
    /// Weak handle to the open APT viewer window. Populated by
    /// [`crate::apt_viewer::open_apt_viewer_if_needed`]; cleared
    /// by the window's `close-request` handler alongside
    /// `apt_viewer`. Auto-record's LOS save path uses this to
    /// `.close()` the viewer after the PNG export finishes so
    /// the next pass starts with a fresh viewer instead of
    /// stale lines from the prior pass. Mirrors the
    /// `lrpt_viewer_window` weak-ref pattern. Per a user
    /// request during PR #554 live testing.
    pub apt_viewer_window: RefCell<Option<gtk4::glib::WeakRef<libadwaita::Window>>>,
    /// Bounded APT pass and outstanding PNG exports, independent of GTK windows.
    pub(crate) apt_recording: crate::apt_viewer::AptRecording,
    /// `true` when the user closes the window the app should hide
    /// instead of exiting. Default `true` — set by `build_window`
    /// from the persisted config (key `close_to_tray`). Per #512.
    pub close_to_tray: Cell<bool>,
    /// `true` once the user has hidden the window at least once with
    /// the close button — used to fire the "App still running in
    /// tray …" toast exactly once per fresh config. Per #512.
    pub tray_first_close_seen: Cell<bool>,
    /// `true` while the tray service is alive and registered with
    /// the session bus. Defaults `true` (optimistic) and is flipped
    /// to `false` if `sdr_tray::spawn` returns Err. The close-request
    /// handler short-circuits to `Propagation::Proceed` when this is
    /// false. Per #512.
    pub tray_available: Cell<bool>,
    /// `true` while a `StartAudioRecording` is in flight. Used by
    /// `AppState::is_recording` to gate the tray-Quit confirmation.
    /// Per #512.
    pub audio_recording_active: Cell<bool>,
    /// `true` while a `StartIqRecording` is in flight. Per #512.
    pub iq_recording_active: Cell<bool>,
    /// `(satellite_norad_id, aos_time)` for the currently-recording
    /// LRPT pass, or `None` between passes. Set by the
    /// `RecorderAction::StartAutoRecord` LRPT arm at AOS, cleared
    /// after `RecorderAction::SaveLrptPass` completes its async
    /// composite + per-APID PNG export — but only if the slot
    /// still holds the same pass we entered the LOS export with.
    /// Mirrors the APT recorder's compare-and-clear
    /// pattern from PR #571 round 4: with composite work added to
    /// LOS, the export window grew long enough that pass N+1 can
    /// AOS while pass N is still encoding. Without the snapshot +
    /// compare guard, pass N's completion would clobber the new
    /// pass's slot to `None` and `is_recording()` would lie about
    /// the in-flight pass. Per CR round 2 on PR #575.
    pub lrpt_recording_pass: RefCell<Option<(u32, jiff::Timestamp)>>,
    pub(crate) lrpt_saves: crate::lrpt_viewer::recording::LrptSaves,
    /// Owned handle to the tray service. Held in `AppState` so the
    /// `tray-quit` action can `shutdown()` to join the worker thread
    /// before `app.release()`. Per #512.
    pub tray_handle: RefCell<Option<sdr_tray::TrayHandle>>,
    /// RAII guard for `app.hold()`. The gio binding turns hold/release
    /// into a guard whose `Drop` calls `release()`. Stash it here so
    /// the application keeps running across last-window-close — the
    /// `tray-quit` action (added in CT-11) takes + drops it to
    /// trigger the natural shutdown. Per #512.
    pub app_hold_guard: RefCell<Option<gtk4::gio::ApplicationHoldGuard>>,
    /// Currently-open Meteor-M LRPT viewer window, or `None`
    /// when no viewer is open. Same lifecycle pattern as
    /// `apt_viewer` above. Per epic #469 task 7.
    pub lrpt_viewer: RefCell<Option<crate::lrpt_viewer::LrptImageView>>,
    /// Weak handle to the open LRPT viewer window so the
    /// `app.lrpt-open` action can `present()` (raise) an
    /// already-open-but-buried viewer instead of being a
    /// silent no-op. Cleared by the viewer's `close-request`
    /// alongside `lrpt_viewer`. Weak rather than strong so the
    /// `AppState` slot doesn't keep the window alive past its
    /// natural lifetime (the GTK toplevel registry owns the
    /// strong ref). Per `CodeRabbit` round 13 on PR #543.
    pub lrpt_viewer_window: RefCell<Option<gtk4::glib::WeakRef<libadwaita::Window>>>,
    /// Long-lived shared image handle for the LRPT decoder /
    /// viewer. Allocated once per process — every pass reuses
    /// the same handle so the open viewer's poll tick keeps
    /// reading from the same `Arc<Mutex<…>>` even as the DSP
    /// thread tears down + re-inits the per-pass decoder.
    /// Cleared between passes via `LrptImage::clear` rather
    /// than reconstructed.
    pub lrpt_image: sdr_radio::lrpt_image::LrptImage,
    /// Currently-open ISS SSTV viewer, or `None` when no viewer
    /// is open. Same lifecycle pattern as `apt_viewer`. Set by
    /// [`crate::sstv_viewer::open_sstv_viewer_if_needed`]; cleared
    /// by the window's `close-request` handler. Per epic #472.
    pub sstv_viewer: RefCell<Option<crate::sstv_viewer::SstvImageView>>,
    /// Weak handle to the open SSTV viewer window. Cleared alongside
    /// `sstv_viewer`. Weak so `AppState` doesn't keep the window
    /// alive past its natural lifetime. Per epic #472.
    pub sstv_viewer_window: RefCell<Option<gtk4::glib::WeakRef<libadwaita::Window>>>,
    /// Long-lived shared SSTV image handle. Allocated once per
    /// process; the DSP tap pushes decoded scan lines into it,
    /// the viewer reads it, and the LOS save drains completed
    /// images via `SstvImage::handle()`. Cleared between images
    /// by `take_completed` inside the DSP tap. Per epic #472.
    pub sstv_image: sdr_radio::sstv_image::SstvImage,
    /// Accumulated completed SSTV images for this pass, drained
    /// at LOS by `SaveSstvPass`. Each entry is a `CompletedSstvImage`
    /// received via `DspToUi::SstvImageComplete`. The wiring layer
    /// appends images here as they arrive so the LOS save can write
    /// them all in arrival order (`img0.png`, `img1.png`, …).
    /// Per epic #472.
    pub(crate) sstv_completed_images: RefCell<SstvFrames>,
    /// Dir-tagged retry buffer for SSTV images whose LOS save
    /// failed. Each entry is a [`PendingSstvExport`] keyed by the
    /// pass's original `sstv-iss-{ts}` directory so retries write
    /// back to the right pass folder instead of bleeding into the
    /// current pass's directory. The next `SaveSstvPass` retries
    /// each batch against its own dir; entries that still fail
    /// stay queued for another attempt. Per CR round 6 #21 on
    /// PR #599 (refines round 5 #20's dir-less design).
    pub sstv_pending_export: RefCell<Vec<PendingSstvExport>>,
    /// `(satellite_norad_id, aos_time)` for the currently-recording
    /// SSTV pass, or `None` between passes. Mirrors
    /// `lrpt_recording_pass` — used by `is_recording()` and the
    /// LOS compare-and-clear guard. Per epic #472.
    pub sstv_recording_pass: RefCell<Option<(u32, jiff::Timestamp)>>,
    /// Currently-open WEFAX chart viewer, or `None` when no viewer
    /// is open. Same lifecycle pattern as `apt_viewer` / `sstv_viewer`.
    /// Set by [`crate::wefax_viewer::open_wefax_viewer_if_needed`];
    /// cleared by the window's `close-request` handler. Issue #877.
    pub wefax_viewer: RefCell<Option<crate::wefax_viewer::WefaxImageView>>,
    /// Weak handle to the open WEFAX viewer window. Cleared alongside
    /// `wefax_viewer`. Weak so `AppState` doesn't keep the window
    /// alive past its natural lifetime. Issue #877.
    pub wefax_viewer_window: RefCell<Option<gtk4::glib::WeakRef<libadwaita::Window>>>,
    /// Long-lived shared WEFAX image handle. Allocated once per
    /// process; the DSP tap pushes decoded scan lines into it and
    /// the viewer reads it. Cleared between charts by
    /// `take_completed` inside the DSP tap. Issue #877.
    pub wefax_image: sdr_radio::wefax_image::WefaxImage,
    /// Automatic saves and manual viewer exports can outlive the viewer.
    pub(crate) wefax_saves: crate::wefax_viewer::ChartSaves,
    /// Pure WEFAX auto-catch state machine (epic #913, Task 6). Ticked
    /// by `window::wefax::spawn_wefax_tick` every ~500 ms while
    /// `wefax_enabled` is set; each `Action` it returns is run through
    /// `window::wefax::interpret_wefax_action`.
    pub wefax_catcher: RefCell<crate::sidebar::wefax_catcher::WefaxCatcher>,
    /// User intent survives a satellite pass, but ends on source stop.
    pub wefax_enabled: Cell<bool>,
    /// Shared so source stop can finalize an interrupted pass immediately.
    pub(crate) auto_recorder: RefCell<crate::sidebar::satellites_recorder::AutoRecorder>,
    pub(crate) pass_log: crate::pass_log::PassLog,
    pub(crate) satellite_handoff: RefCell<SatelliteHandoff>,
    /// Guards against spawning a second `glib::timeout_add_local` tick
    /// loop if the enable switch is flipped off and back on before the
    /// prior loop's final tick has run.
    pub wefax_tick_armed: Cell<bool>,
    /// Latest decoder phase from `DspToUi::WefaxState`, fed into the
    /// next `TickCtx` so the catcher can see the `Locked -> Imaging`
    /// and `Imaging -> Stopped` transitions it drives off of.
    pub wefax_last_state: Cell<sdr_core::messages::WefaxState>,
    /// Latest edge-triggered fax-subcarrier presence from
    /// `DspToUi::WefaxPresence`, fed into the next `TickCtx`.
    pub wefax_present: Cell<bool>,
    /// The user's tune snapshotted at auto-catch enable time. Held
    /// constant while enabled and handed to every `TickCtx` — the
    /// catcher's own `go_idle`/false-lock/presence-loss paths restore
    /// from their own captured copy, but this is the value a fresh
    /// `Idle -> Scanning` transition snapshots from.
    pub wefax_saved_tune: RefCell<crate::sidebar::wefax_catcher::SavedTune>,
    /// Runtime handles for the docked WEFAX activity panel (epic
    /// #913). Stashed by `crate::window::wefax::connect_wefax_panel`
    /// so the `DspToUi::WefaxState` handler and the tick driver can
    /// update the status label / read the station combo without
    /// re-walking the widget tree. Mirrors `orbcomm_panel_handles`.
    pub wefax_panel_handles: RefCell<Option<Rc<crate::sidebar::wefax_panel::WefaxPanelHandles>>>,
    /// ACARS toggle (mirrors persisted `acars_enabled`).
    pub acars_enabled: Cell<bool>,
    /// User-facing waterfall master toggle. Mirrors the persisted
    /// `ui_display_waterfall_enabled` config key. Combined with
    /// `waterfall_window_minimized` to drive the DSP-side
    /// `SetFftEnabled` gate — see `resolve_waterfall_gate`. Per #646.
    pub waterfall_user_enabled: Cell<bool>,
    /// Transient window-minimize state. Updated by the `GdkToplevel`
    /// state-notify handler when the compositor reports the
    /// application window is minimized; reverted when restored.
    /// Combines with `waterfall_user_enabled` to suspend FFT
    /// compute even when the user has the toggle on. Default false
    /// — best-effort: not all compositors fire `MINIMIZED` state
    /// changes, in which case auto-pause is a no-op and the user
    /// toggle remains the only gate. Per #647.
    pub waterfall_window_minimized: Cell<bool>,
    /// Bounded ring of recent decoded messages. Cap is set
    /// from `acars_recent_keep_count` config (default 500).
    pub acars_recent: RefCell<VecDeque<AcarsMessage>>,
    /// Cumulative decoded-message count since toggle-on.
    /// Reset by `SetAcarsEnabled(true)` — gives the UI a
    /// running counter without scanning the bounded ring.
    pub acars_total_count: Cell<u64>,
    /// Latest per-channel stats, populated by the
    /// `DspToUi::AcarsChannelStats` arm. Defaulted on init.
    pub acars_channel_stats: RefCell<Vec<ChannelStats>>,
    /// Mirror of the DSP-side snapshot, populated when the
    /// engage ack arrives. Lets the UI display "restoring
    /// to `{prior_freq}`" hints on disengage.
    pub acars_pre_lock_state: RefCell<Option<PreLockSnapshot>>,
    /// Currently-open ACARS viewer window, or `None` when no
    /// viewer is open. `glib::WeakRef` so the `AppState` slot
    /// doesn't keep the window alive past its natural
    /// lifetime. Set by [`crate::acars_viewer::open_acars_viewer_if_needed`];
    /// cleared by the window's `close-request` handler.
    pub acars_viewer_window: RefCell<Option<gtk4::glib::WeakRef<libadwaita::Window>>>,
    /// Per-viewer mutable handles (column-view store, filter,
    /// status label, etc). `Some` only while a viewer window
    /// is open. Set by `acars_viewer::build_acars_viewer_window`;
    /// cleared by the window's close-request handler alongside
    /// `acars_viewer_window`. Held in `Rc` so the close-request
    /// closure and the message-append site in `window.rs` can
    /// both reach it without lifetime juggling.
    pub acars_viewer_handles: RefCell<Option<Rc<crate::acars_viewer::ViewerHandles>>>,
    /// Pre-engage tune snapshot (`(center_freq_hz, vfo_offset_hz)`),
    /// captured by the `AcarsEnabledChanged(Ok(true))` arm so the
    /// disengage path can restore the header frequency selector,
    /// spectrum center, and VFO marker together. The DSP retunes
    /// silently on engage/disengage (no `Tune` / `VfoOffsetChanged`
    /// ack), and the controller's restore path explicitly reapplies
    /// the snapshot offset (CR round 13 on PR #584), so the UI
    /// snapshot needs both fields — collapsing into a single
    /// displayed-frequency value would leave `state.center_frequency`
    /// stale after disengage when a non-zero VFO offset was active
    /// pre-engage. `None` when ACARS is disengaged.
    pub acars_saved_tune: Cell<Option<(f64, f64)>>,
    /// `true` if ACARS was engaged when a satellite auto-record
    /// pass started, captured in the `StartAutoRecord` action
    /// arm so the LOS `RestoreTune` arm can re-engage. Mirrors
    /// the way the recorder saves the user's pre-AOS tune in
    /// `SavedTune` and replays it at LOS — ACARS is just
    /// another piece of pre-AOS state that needs to round-trip.
    pub acars_was_engaged_pre_pass: Cell<bool>,
    /// `true` while a `UiToDsp::SetAcarsEnabled(_)` is in flight
    /// (sent by the Aviation panel toggle, awaiting an
    /// `AcarsEnabledChanged` ack). The 4 Hz panel refresh tick
    /// reads this to skip the switch-state mirror while a
    /// transition is pending — without it, the tick would see
    /// the not-yet-updated `acars_enabled` cell, flip the
    /// switch back to the old value, and re-enter
    /// `connect_active_notify` with the inverse command (race
    /// against controller latency). Cleared in every
    /// `AcarsEnabledChanged` arm (`Ok(true)` / `Ok(false)` /
    /// `Err`).
    pub acars_pending: Cell<bool>,
    /// Pre-engage audio volume captured by the
    /// `AcarsEnabledChanged(Ok(true))` arm so the disengage path
    /// can restore it. While ACARS is engaged the speaker output
    /// is meaningless (the demod is parked on whatever single
    /// VFO position the user had pre-engage; the 6 ACARS channels
    /// are decoded silently in parallel), so we auto-mute on
    /// engage (issue #588) and restore on disengage. Per-session
    /// override: if the user manually re-raises volume mid-session,
    /// the disengage arm respects that and skips restore.
    pub acars_saved_volume: Cell<Option<f32>>,
    /// Mirror of `suppress_bandwidth_notify` for the volume
    /// `ScaleButton`. Set around programmatic `set_value` calls
    /// from the `AcarsEnabledChanged` arm so the auto-mute /
    /// auto-restore doesn't write 0.0 back to config or
    /// re-enter `send_dsp` from the value-changed handler.
    pub suppress_volume_notify: Cell<bool>,
    /// Orbcomm toggle, ack-driven mirror of the DSP-side decode-tap
    /// state (issue #865, Task 11). Unlike ACARS this is a plain
    /// bool with no geometry lock to unwind, so there's no paired
    /// `*_pending` flag — the panel's enable switch tracks the ack
    /// directly rather than optimistically, per
    /// `crate::sidebar::orbcomm_panel`'s doc comments.
    pub orbcomm_enabled: Cell<bool>,
    /// Latest per-channel Orbcomm stats, populated by the
    /// `DspToUi::OrbcommChannelStats` arm. Mirrors
    /// `acars_channel_stats`; consumed by the Orbcomm panel's
    /// channel-activity grid and the packet-type breakdown's
    /// checksum-fail / repaired totals.
    pub orbcomm_channel_stats: RefCell<Vec<sdr_orbcomm::ChannelStats>>,
    /// Runtime handles for the docked Orbcomm activity panel
    /// (epic #867). Stashed by
    /// [`crate::sidebar::orbcomm_panel::connect_orbcomm_panel`] so the
    /// `DspToUi::Orbcomm*` dispatch sites can drive the log, channel
    /// grid, By-Spacecraft list, breakdown, and enable-switch ack.
    /// The panel lives for the app lifetime, so this is set once and
    /// never cleared. Replaces the retired `orbcomm_viewer_*` slots.
    pub orbcomm_panel_handles:
        RefCell<Option<Rc<crate::sidebar::orbcomm_panel::OrbcommPanelHandles>>>,
    /// "Heard via Orbcomm" session tracker (issue #865, Task 12):
    /// every spacecraft `sat_id` seen this session, when it was last
    /// heard, and its last-known position / velocity / sat-clock.
    /// Updated by the `DspToUi::OrbcommEvent` arm on every `Sync` /
    /// `Ephemeris` packet; read by the Orbcomm panel's By-Spacecraft
    /// rebuild. Deliberately data-only (no GTK type) so the
    /// `dsp_events` handler doesn't need to know about the panel's
    /// widgets — mirrors `orbcomm_channel_stats`.
    pub orbcomm_heard: RefCell<crate::sidebar::satellites_heard::HeardSatellites>,
    /// Session packet-type tally driving the Orbcomm panel's
    /// "Packet types" breakdown (epic #867). Recorded on every
    /// `DspToUi::OrbcommEvent`; reset when the decoder is disabled.
    /// Pure UI-side classification — the decoder emits no per-type
    /// counts.
    pub orbcomm_tally: RefCell<crate::orbcomm_tally::OrbcommTally>,
    /// Learned `sat_id → name` table (epic #865 identification):
    /// spacecraft names inferred from ephemeris/TLE correlation and
    /// persisted under a JSON object key, mirroring the
    /// watched-satellites precedent. Populated by later wiring
    /// (Task 5/7); empty at construction.
    pub orbcomm_sat_names: RefCell<std::collections::HashMap<u8, String>>,
    /// Parsed Orbcomm TLE candidates (name + propagatable
    /// `Satellite`) loaded from the shared TLE cache. Populated by
    /// later wiring (Task 5/7); empty at construction.
    pub orbcomm_tles: RefCell<Vec<(String, sdr_sat::Satellite)>>,
    /// Shared TLE cache handle — the SAME `Arc` the satellites panel
    /// holds, threaded in by `connect_orbcomm_panel` (Task 7) so
    /// `refresh_orbcomm_tles` (armed from decode-enable and the
    /// satellites-panel TLE-refresh button) can kick an off-GTK-thread
    /// Orbcomm TLE group refresh without constructing a second
    /// `TleCache`. `None` when the platform refused a cache directory,
    /// mirroring the satellites panel's `Option`.
    pub orbcomm_tle_cache: RefCell<Option<std::sync::Arc<sdr_sat::TleCache>>>,
    /// Shared config handle (same `Arc` the satellites panel and the
    /// rest of the app use — never a second `ConfigManager`
    /// instance). Needed by `dsp_events::orbcomm_events::maybe_identify`
    /// to persist a learned `sat_id → name` table via
    /// `crate::sidebar::orbcomm_persistence::save_orbcomm_sat_names`.
    pub config: std::sync::Arc<sdr_config::ConfigManager>,
    pub(crate) satellite_catalog: Rc<sdr_sat::SatelliteCatalog>,
    /// Stash for the **full batch** of `RecorderAction`s a
    /// recorder tick yielded when ACARS was engaged. The
    /// recorder tick site detects a `StartAutoRecord` in the
    /// batch, stashes the entire `Vec` (including any
    /// `StartAutoAudioRecord`, `ResetImagingDecoders`, etc.
    /// that fire alongside) here, and dispatches
    /// `SetAcarsEnabled(false)`. The
    /// `AcarsEnabledChanged(Ok(false))` handler drains the
    /// `Vec` and replays each action through the stashed
    /// `recorder_action_interpreter`. On `Err` the entire
    /// batch is dropped and the pass aborted with a toast.
    /// Storing the whole batch — not just the
    /// `StartAutoRecord` — is what makes the disengage ack a
    /// real gate (CR round 1 on PR #591). Issue #589.
    pub pending_aos_actions: RefCell<Option<Vec<sdr_ui_recorder_action::RecorderAction>>>,
    /// Late-bound `Weak` handle to `connect_satellites_panel`'s
    /// `interpret_action` closure so the
    /// `AcarsEnabledChanged(Ok(false))` arm can replay deferred
    /// AOS actions without `handle_dsp_message` having to plumb
    /// the closure through its already-long parameter list.
    ///
    /// Stored as `Weak` rather than `Rc` to avoid a retain
    /// cycle: the closure itself captures `Rc<AppState>` (and
    /// other widget `Rc`s that hold `AppState` transitively), so
    /// a strong handle here would keep the window tree alive
    /// past close. The strong owner of the closure is the
    /// recorder tick's `glib::timeout_add_local`, which drops
    /// when the timeout returns Break (or the main loop quits).
    /// Replay sites upgrade to `Rc` per call and skip silently
    /// when the upgrade fails (closure already dropped). Issue
    /// #589 / CR round 1 on PR #591.
    pub recorder_action_interpreter: RefCell<Option<RecorderActionInterpreterWeak>>,
}

/// `Weak` handle to a `RecorderAction` interpreter closure.
/// Boxed dyn `Fn`; replay sites call `Weak::upgrade` to get an
/// `Rc<dyn Fn>` and skip if `None`.
pub type RecorderActionInterpreterWeak = Weak<dyn Fn(sdr_ui_recorder_action::RecorderAction)>;

/// Re-export wrapper so the `AppState` struct can name the
/// `RecorderAction` type without pulling the entire
/// `sidebar::satellites_recorder` module path into every
/// `AppState` consumer's import graph.
pub mod sdr_ui_recorder_action {
    pub use crate::sidebar::satellites_recorder::Action as RecorderAction;
}

/// Ownership of the receiver across both physical retunes of a live
/// WEFAX handoff. Passes on other sources keep their normal tune path.
pub(crate) enum SatelliteHandoff {
    Idle,
    Waiting(Vec<sdr_ui_recorder_action::RecorderAction>),
    /// DSP accepted the frequency. Mirror it without tuning a second time.
    Confirmed,
    Active,
    FromWefax,
    Restoring(crate::sidebar::satellites_recorder::SavedTune),
}

impl AppState {
    pub(crate) fn stop_pending(&self) -> bool {
        self.play_after_stop.get().is_some()
    }

    pub(crate) fn request_playback(&self, play: bool) {
        if self.stop_pending() {
            self.play_after_stop.set(Some(play));
        } else if self.is_running.replace(play) != play {
            if play {
                self.send_dsp(UiToDsp::Start);
            } else {
                self.play_after_stop.set(Some(false));
                self.send_dsp(UiToDsp::Stop);
            }
        }
    }

    /// Called after the interrupted recording and WEFAX have queued all
    /// restore commands, so they precede any restart on the DSP channel.
    pub(crate) fn finish_source_stop(&self) {
        let restart = self.play_after_stop.take().unwrap_or(false);
        self.is_running.set(false);
        if restart {
            self.request_playback(true);
        }
    }

    pub(crate) fn satellite_owns_receiver(&self) -> bool {
        !matches!(*self.satellite_handoff.borrow(), SatelliteHandoff::Idle)
    }

    /// A scan cancellation must not delay an eligible pass. The recorder
    /// can still correct its return tune while waiting for the handoff.
    pub(crate) fn recorder_waiting(&self) -> bool {
        self.stop_pending()
            || self.satellite_tune_pending()
            || self.pending_aos_actions.borrow().is_some()
    }

    pub(crate) fn satellite_tune_pending(&self) -> bool {
        matches!(
            *self.satellite_handoff.borrow(),
            SatelliteHandoff::Waiting(_) | SatelliteHandoff::Restoring(_)
        )
    }

    pub(crate) fn satellite_blocks_tuning(&self) -> bool {
        matches!(
            *self.satellite_handoff.borrow(),
            SatelliteHandoff::Waiting(_)
                | SatelliteHandoff::FromWefax
                | SatelliteHandoff::Restoring(_)
        )
    }

    /// Create a new `AppState` wrapped in `Rc` for GTK closure sharing.
    ///
    /// The `ui_tx` sender is used to dispatch commands to the DSP thread.
    pub fn new_shared(
        ui_tx: mpsc::Sender<UiToDsp>,
        config: std::sync::Arc<sdr_config::ConfigManager>,
    ) -> Rc<Self> {
        let overrides = config.satellite_overrides();
        let satellite_catalog = Rc::new(sdr_sat::SatelliteCatalog::new(&overrides));
        let recent_keep = crate::acars_config::default_recent_keep() as usize;
        let state = Rc::new(Self {
            is_running: Cell::new(false),
            play_after_stop: Cell::new(None),
            source_id: Cell::default(),
            gain: GainSelector::default(),
            rates: RateSelector::default(),
            quitting: Cell::new(false),
            bias_status: Cell::new(None),
            suppress_airspy_unit_notify: Cell::new(false),
            center_frequency: Cell::new(DEFAULT_CENTER_FREQUENCY_HZ),
            tune_id: Cell::new(0),
            airspy_request: Cell::new(None),
            last_dispatched_vfo_offset_hz: Cell::new(0.0),
            vfo_replies_pending: Cell::new(0),
            last_doppler_target_hz: Cell::new(None),
            doppler_tracker: RefCell::default(),
            doppler_paused_for_scanner: Cell::new(false),
            demod_mode: Cell::new(DemodMode::Wfm),
            ui_tx,
            suppress_bandwidth_notify: Cell::new(false),
            suppress_demod_notify: Cell::new(false),
            scanner_target: RefCell::new(None),
            scanner_handoff: ScannerHandoff::default(),
            suppress_gate_notify: Cell::new(false),
            pending_channel_marker: RefCell::new(None),
            // Initialize to `RTL_TCP_STATE_DISC_DISCONNECTED` — same
            // as the connection manager's initial state so the first
            // real transition into ControllerBusy / AuthRequired /
            // AuthFailed is correctly detected as an edge.
            converter_offset_mhz: Cell::new(0.0),
            converter_edits_pending: Cell::new(0),
            last_rtl_tcp_state_disc: Cell::new(RTL_TCP_STATE_DISC_DISCONNECTED),
            rtl_tcp_active_server: RefCell::new(String::new()),
            rtl_tcp_hydration_in_progress: std::cell::Cell::new(false),
            apt_viewer: RefCell::new(None),
            apt_viewer_window: RefCell::new(None),
            apt_recording: crate::apt_viewer::AptRecording::default(),
            close_to_tray: Cell::new(true),
            tray_first_close_seen: Cell::new(false),
            tray_available: Cell::new(true),
            audio_recording_active: Cell::new(false),
            iq_recording_active: Cell::new(false),
            lrpt_recording_pass: RefCell::new(None),
            lrpt_saves: crate::lrpt_viewer::recording::LrptSaves::default(),
            tray_handle: RefCell::new(None),
            app_hold_guard: RefCell::new(None),
            lrpt_viewer: RefCell::new(None),
            lrpt_viewer_window: RefCell::new(None),
            lrpt_image: sdr_radio::lrpt_image::LrptImage::new(),
            sstv_viewer: RefCell::new(None),
            sstv_viewer_window: RefCell::new(None),
            sstv_image: sdr_radio::sstv_image::SstvImage::new(),
            sstv_completed_images: RefCell::default(),
            sstv_pending_export: RefCell::new(Vec::new()),
            sstv_recording_pass: RefCell::new(None),
            wefax_viewer: RefCell::new(None),
            wefax_viewer_window: RefCell::new(None),
            wefax_image: sdr_radio::wefax_image::WefaxImage::new(),
            wefax_saves: crate::wefax_viewer::ChartSaves::default(),
            wefax_catcher: RefCell::new(crate::sidebar::wefax_catcher::WefaxCatcher::new()),
            wefax_enabled: Cell::new(false),
            auto_recorder: RefCell::default(),
            pass_log: crate::pass_log::PassLog::default(),
            satellite_handoff: RefCell::new(SatelliteHandoff::Idle),
            wefax_tick_armed: Cell::new(false),
            wefax_last_state: Cell::new(sdr_core::messages::WefaxState::Idle),
            wefax_present: Cell::new(false),
            wefax_saved_tune: RefCell::new(crate::sidebar::wefax_catcher::SavedTune::default()),
            wefax_panel_handles: RefCell::new(None),
            acars_enabled: Cell::new(false),
            // Default-on; loaded from config in `connect_display_panel`.
            waterfall_user_enabled: Cell::new(true),
            waterfall_window_minimized: Cell::new(false),
            acars_recent: RefCell::new(VecDeque::with_capacity(recent_keep)),
            acars_total_count: Cell::new(0),
            acars_channel_stats: RefCell::new(Vec::new()),
            acars_pre_lock_state: RefCell::new(None),
            acars_viewer_window: RefCell::new(None),
            acars_viewer_handles: RefCell::new(None),
            acars_saved_tune: Cell::new(None),
            acars_was_engaged_pre_pass: Cell::new(false),
            acars_pending: Cell::new(false),
            acars_saved_volume: Cell::new(None),
            suppress_volume_notify: Cell::new(false),
            orbcomm_enabled: Cell::new(false),
            orbcomm_channel_stats: RefCell::new(Vec::new()),
            orbcomm_panel_handles: RefCell::new(None),
            orbcomm_heard: RefCell::new(crate::sidebar::satellites_heard::HeardSatellites::new()),
            orbcomm_tally: RefCell::new(crate::orbcomm_tally::OrbcommTally::default()),
            orbcomm_sat_names: RefCell::new(std::collections::HashMap::new()),
            orbcomm_tles: RefCell::new(Vec::new()),
            orbcomm_tle_cache: RefCell::new(None),
            satellite_catalog,
            config,
            pending_aos_actions: RefCell::new(None),
            recorder_action_interpreter: RefCell::new(None),
        });
        state
            .auto_recorder
            .borrow_mut()
            .set_catalog(Rc::clone(&state.satellite_catalog));
        state
    }

    pub(crate) fn dispatch_tune(&self, freq_hz: f64) {
        use crate::sidebar::source_panel::{DEVICE_AIRSPY, load_source_device_index};
        let id = self.tune_id.get().wrapping_add(1);
        self.tune_id.set(id);
        let airspy = load_source_device_index(&self.config) == DEVICE_AIRSPY;
        self.airspy_request.set(airspy.then_some(AirspyRequest {
            id,
            later_vfo_hz: None,
        }));
        self.send_dsp(UiToDsp::Tune { id, freq_hz });
    }

    /// Send a command to the DSP thread, logging on failure.
    pub fn send_dsp(&self, msg: UiToDsp) {
        let converter_edit = matches!(msg, UiToDsp::SetConverterOffset(_));
        let center_tune = matches!(msg, UiToDsp::Tune { .. });
        let offset = match &msg {
            UiToDsp::SetVfoOffset(hz) => Some(*hz),
            _ => None,
        };
        let handoff = self.scanner_handoff.after_command(&msg);
        if let Err(e) = self.ui_tx.send(msg) {
            tracing::warn!("failed to send DSP command: {e}");
            return;
        }
        self.scanner_handoff.commit(handoff);
        if center_tune {
            self.expect_vfo_reply();
        } else if let Some(hz) = offset {
            self.note_vfo_request(hz);
        }
        if converter_edit {
            self.converter_edits_pending
                .set(self.converter_edits_pending.get() + 1);
        }
    }

    /// Compute the waterfall gate (`user_enabled && !window_minimized`),
    /// dispatch a `SetFftEnabled(bool)` to the DSP, and return the
    /// resolved boolean so the caller can drive any UI-side cleanup
    /// (e.g. clearing the waterfall surface when the gate goes
    /// false; per #646 the visible waterfall + spectrum trace + signal-
    /// history chart must reset rather than freezing on stale data).
    /// Called from the user-toggle handler (#646), the window-minimize
    /// handler (#647), and once at startup so the engine starts in
    /// the resolved state. Cheap to call — Cell reads are unsynchronized.
    pub fn resolve_and_send_waterfall_gate(&self) -> bool {
        let enabled = self.waterfall_user_enabled.get() && !self.waterfall_window_minimized.get();
        self.send_dsp(UiToDsp::SetFftEnabled(enabled));
        enabled
    }

    /// `true` if the app is actively writing pass artifacts to disk
    /// OR holds in-memory imagery that hasn't been flushed yet — any
    /// APT pass, LRPT pass, SSTV pass, audio recording, IQ recording,
    /// scheduled attempts or pending log writes, queued [`PendingSstvExport`]
    /// retry batches, a live or queued WEFAX
    /// chart, a pending save or a chart imaging under auto-catch.
    /// Used to gate the tray-Quit confirmation modal.
    ///
    /// Maintenance contract: every new "we're writing pass artifacts"
    /// state added to `AppState` MUST be OR-ed in here, and the
    /// table-driven test in `is_recording_table` must be extended.
    /// Otherwise a future recording type can be silently dropped on Quit.
    ///
    /// Per CR round 9 #28 on PR #599 for the `sstv_pending_export`
    /// branch — without it, an LOS save failure would leave decoded
    /// imagery only in memory and the user could quit without warning.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.pass_log.in_progress()
            || self.apt_recording.in_progress()
            || self.lrpt_recording_pass.borrow().is_some()
            || self.lrpt_saves.in_progress()
            || self.sstv_recording_pass.borrow().is_some()
            || !self.sstv_pending_export.borrow().is_empty()
            || self.audio_recording_active.get()
            || self.iq_recording_active.get()
            || self.wefax_image.has_unsaved_chart()
            || self.wefax_saves.in_progress()
            || matches!(
                self.wefax_catcher.borrow().state(),
                crate::sidebar::wefax_catcher::CatcherState::Imaging { .. }
            )
    }

    /// A scan and a satellite takeover must agree on the return channel.
    pub(crate) fn update_wefax_return(
        &self,
        update: impl Fn(&mut crate::sidebar::wefax_catcher::SavedTune),
    ) {
        update(&mut self.wefax_saved_tune.borrow_mut());
        if let Some(saved) = self.wefax_catcher.borrow_mut().saved_tune_mut() {
            update(saved);
        }
    }

    fn expect_vfo_reply(&self) {
        self.vfo_replies_pending
            .set(self.vfo_replies_pending.get() + 1);
        self.last_doppler_target_hz.set(None);
    }

    pub(crate) fn vfo_pending(&self) -> bool {
        self.vfo_replies_pending.get() != 0
    }

    /// Earlier replies are superseded by the newer pending command.
    pub(crate) fn finish_vfo_request(&self) -> bool {
        self.vfo_replies_pending
            .set(self.vfo_replies_pending.get().saturating_sub(1));
        !self.vfo_pending()
    }

    /// Track both spectrum gestures and commands from the rest of GTK.
    /// Receiver echoes also update the baseline, without recording an edit.
    pub(crate) fn note_vfo_request(&self, hz: f64) {
        self.expect_vfo_reply();
        self.scanner_handoff.note_offset();
        self.last_dispatched_vfo_offset_hz.set(hz);
        if let Some(mut request) = self.airspy_request.get() {
            request.later_vfo_hz = Some(hz);
            self.airspy_request.set(Some(request));
        }
        // A gesture after Cancel targets the displayed center. Don't apply
        // an offset from a different manual target to the fallback channel.
        if self.wefax_catcher.borrow().is_cancelling() {
            self.update_wefax_return(|saved| {
                if saved.center_hz.to_bits() == self.center_frequency.get().to_bits() {
                    saved.vfo_offset_hz = hz;
                }
            });
        }
    }

    pub fn dispatch_vfo_offset(&self, hz: f64) {
        self.send_dsp(UiToDsp::SetVfoOffset(hz));
    }
}

#[cfg(test)]
mod tests;
