//! `DspToUi` event dispatch — the poll-loop message handler and its
//! toast helpers.

use gtk4::prelude::*;
use libadwaita::prelude::*;

mod acars_events;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod acars_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod airspy_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod apt_tests;
mod cluster_events;
#[cfg(test)]
mod inversion_tests;
#[cfg(test)]
mod misrouted_tests;
mod orbcomm_events;
#[cfg(test)]
mod pass_log_tests;
mod scanner_events;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod scanner_handoff_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod sstv_tests;
#[cfg(test)]
pub(super) mod test_support;
mod wefax_save;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod wefax_tests;
use acars_events::{
    on_acars_channel_stats, on_acars_enabled_changed, on_acars_message, on_acars_output_error,
};
use orbcomm_events::{on_orbcomm_channel_stats, on_orbcomm_enabled_changed, on_orbcomm_event};
use scanner_events::{
    on_scanner_active_channel_changed, on_scanner_empty_rotation, on_scanner_mutex_stopped,
    on_scanner_state_changed,
};

use super::{
    AppState, DspToUi, Rc, RefCell, StatusBar, adw, apply_rtl_tcp_connection_state, glib,
    handle_rtl_tcp_state_toast, header, plain_toast, sidebar, spectrum,
    update_bandwidth_reset_sensitivity, update_bandwidth_row_range_for_mode,
    update_vfo_reset_button_visibility,
};

/// Widget/state references the `DspToUi` poll loop hands to
/// [`handle_dsp_message`]. Built once in `build_window` and moved
/// into the poll closure — same clones, same lifecycles as the
/// former 30-parameter signature, minus the signature.
pub(super) struct DspEventCtx {
    pub(super) tune_ctx: super::TuneCtx,
    pub(super) spectrum_handle: Rc<spectrum::SpectrumHandle>,
    pub(super) play_button_weak: glib::WeakRef<gtk4::ToggleButton>,
    pub(super) state: Rc<AppState>,
    pub(super) toast_overlay_weak: glib::WeakRef<adw::ToastOverlay>,
    pub(super) status_bar: Rc<StatusBar>,
    pub(super) gain_row: adw::SpinRow,
    pub(super) agc_row: adw::ComboRow,
    pub(super) record_audio_row: adw::SwitchRow,
    pub(super) record_iq_row: adw::SwitchRow,
    pub(super) radio_panel: sidebar::radio_panel::RadioPanel,
    pub(super) scanner_panel: sidebar::scanner_panel::ScannerPanel,
    pub(super) freq_selector: header::frequency_selector::FrequencySelector,
    pub(super) demod_dropdown: gtk4::DropDown,
    pub(super) sample_rate_row: adw::ComboRow,
    pub(super) airspy_device_row: adw::ComboRow,
    pub(super) bias_tee_row: adw::SwitchRow,
    pub(super) converter_offset_row: adw::SpinRow,
    pub(super) config: std::sync::Arc<sdr_config::ConfigManager>,
    pub(super) decimation_row: adw::ComboRow,
    pub(super) volume_button: gtk4::ScaleButton,
    pub(super) rtl_tcp_status_row_weak: glib::WeakRef<adw::ActionRow>,
    pub(super) rtl_tcp_disconnect_button_weak: glib::WeakRef<gtk4::Button>,
    pub(super) rtl_tcp_retry_button_weak: glib::WeakRef<gtk4::Button>,
    pub(super) rtl_tcp_role_row_weak: glib::WeakRef<adw::ComboRow>,
    pub(super) rtl_tcp_auth_key_row_weak: glib::WeakRef<adw::PasswordEntryRow>,
    pub(super) rtl_tcp_hostname_row_weak: glib::WeakRef<adw::EntryRow>,
    pub(super) rtl_tcp_port_row_weak: glib::WeakRef<adw::SpinRow>,
    pub(super) pending_controller_busy_toasts: Rc<RefCell<Vec<glib::WeakRef<adw::Toast>>>>,
    pub(super) network_sink_status_row_weak: glib::WeakRef<adw::ActionRow>,
    pub(super) transcription_enable_row: adw::SwitchRow,
    /// Resolves the current main window for
    /// [`crate::wefax_viewer::open_wefax_viewer_if_needed`], called
    /// from `on_demod_mode_changed` when the user selects WEFAX demod
    /// mode. Same shape as the `parent_provider` closure `window.rs`
    /// builds for the `app.wefax-open` action — rebuilt here rather
    /// than shared because the action's copy is scoped to a `{ }`
    /// block that ends before `DspEventCtx` is constructed.
    pub(super) wefax_parent_provider: Rc<dyn Fn() -> Option<gtk4::Window>>,
    #[cfg(feature = "sherpa")]
    pub(super) auto_break_row: adw::SwitchRow,
    #[cfg(feature = "sherpa")]
    pub(super) auto_break_min_open_row: adw::SpinRow,
    #[cfg(feature = "sherpa")]
    pub(super) auto_break_tail_row: adw::SpinRow,
    #[cfg(feature = "sherpa")]
    pub(super) auto_break_min_segment_row: adw::SpinRow,
    #[cfg(feature = "sherpa")]
    pub(super) model_row: adw::ComboRow,
}

fn stale_event(ctx: &DspEventCtx, msg: &DspToUi) -> bool {
    // Account for missed hops before ignoring queued bookmark events.
    // Range Search has a separate, session-tagged subscription.
    super::wefax::stale_update(&ctx.state, msg)
        || ctx.state.scanner_handoff.stale(msg)
        || (ctx.state.range_search.selected.get()
            && matches!(
                msg,
                DspToUi::ClusterScanner(_)
                    | DspToUi::ScannerActiveChannelChanged { .. }
                    | DspToUi::ScannerEmptyRotation
                    | DspToUi::ScannerRetuneFailed(_)
                    | DspToUi::ScannerStateChanged(_)
            ))
}

/// Handle a single message from the DSP thread — a one-line-arm
/// dispatch into the `on_*` handlers below.
pub(super) fn handle_dsp_message(msg: DspToUi, ctx: &DspEventCtx) {
    if stale_event(ctx, &msg) {
        return;
    }
    match msg {
        // Legacy channel event. FFT data arrives via SharedFftBuffer.
        DspToUi::FftData(_) => {}
        DspToUi::SignalLevel(level) => on_signal_level(ctx, level),
        DspToUi::Error(err_msg) | DspToUi::ReceiverFailed(err_msg) => on_error(ctx, &err_msg),
        DspToUi::ReceiverReleaseFailed(message) => on_release_failure(ctx, &message),
        DspToUi::TuneResult { id, result } => on_tune_result(&ctx.tune_ctx, id, result),
        DspToUi::WefaxTuneResult { id, result, told } => on_wefax_tune(ctx, id, result, told),
        msg @ (DspToUi::SourceStopped(_) | DspToUi::LrptPassFinalized(_)) => {
            crate::lrpt_viewer::recording::handle_pass_event(&ctx.state, msg, |image| {
                on_source_stopped(ctx, image);
            });
        }
        DspToUi::SatelliteTuneRestored => super::satellites::finish_restore(&ctx.state),
        DspToUi::SatelliteTuneResult(result) => {
            let told = matches!(&result, Err(error) if error.already_told());
            let finished = super::satellites::finish_wefax_handoff(&ctx.state, result);
            on_handoff_reply(ctx, finished, told);
        }
        DspToUi::SampleRateChanged(rate) => on_sample_rate_changed(ctx, rate),
        DspToUi::DisplayBandwidth(raw_rate) => on_display_bandwidth(ctx, raw_rate),
        DspToUi::IqInversionApplied(on) => ctx.spectrum_handle.set_iq_inversion(on),
        msg @ (DspToUi::DeviceInfo(_)
        | DspToUi::ConverterOffsetApplied { .. }
        | DspToUi::IqLossChanged { .. }
        | DspToUi::GainList { .. }
        | DspToUi::AirspyGainResult { .. }
        | DspToUi::SampleRateList { .. }
        | DspToUi::AirspyRateResult { .. }
        | DspToUi::BiasTeeStatus(_)
        | DspToUi::BiasPreferencesChanged(_)
        | DspToUi::AirspyDeviceList(_)) => on_device_capability_event(ctx, msg),
        DspToUi::AudioRecordingStarted(path) => on_audio_recording_started(ctx, &path),
        DspToUi::AudioRecordingStopped => on_audio_recording_stopped(ctx),
        DspToUi::IqRecordingStarted(path) => on_iq_recording_started(ctx, &path),
        DspToUi::IqRecordingStopped(summary) => on_iq_recording_stopped(ctx, &summary),
        DspToUi::DemodModeChanged(new_mode) => on_demod_mode_changed(ctx, new_mode),
        DspToUi::BandwidthChanged(bw) => on_bandwidth_changed(ctx, bw),
        DspToUi::VfoOffsetChanged(offset) => on_vfo_reply(&ctx.tune_ctx, offset),
        DspToUi::VfoOffsetAdjusted(offset) => on_vfo_adjusted(&ctx.tune_ctx, offset),
        DspToUi::CtcssSustainedChanged(sustained) => on_ctcss_sustained_changed(ctx, sustained),
        DspToUi::VoiceSquelchOpenChanged(open) => on_voice_squelch_open_changed(ctx, open),
        DspToUi::RtlTcpConnectionState(conn_state) => on_rtl_tcp_connection_state(ctx, &conn_state),
        DspToUi::NetworkSinkStatus(status) => on_network_sink_status(ctx, &status),
        // --- Scanner (#317) ---
        DspToUi::ClusterScanner(event) => cluster_events::handle(ctx, event),
        DspToUi::ScannerStopped(tune) => scanner_events::on_scanner_stopped(ctx, tune),
        DspToUi::ScannerTuneLost(message) => scanner_events::on_scanner_tune_lost(ctx, message),
        DspToUi::ScannerRetuneFailed(key) => scanner_events::on_scanner_retune_failed(
            &ctx.state,
            &ctx.scanner_panel,
            &ctx.spectrum_handle,
            key,
        ),
        msg @ DspToUi::ScannerActiveChannelChanged { .. } => {
            on_scanner_active_channel_changed(ctx, msg);
        }
        DspToUi::ScannerStateChanged(scanner_state) => on_scanner_state_changed(ctx, scanner_state),
        DspToUi::ScannerEmptyRotation => on_scanner_empty_rotation(ctx),
        DspToUi::AptLine(line) => on_apt_line(&ctx.state, &line),
        DspToUi::SstvVisDetected { mode_label, start } => {
            on_sstv_vis_detected(ctx, mode_label, start);
        }
        DspToUi::SstvLineDecoded(line_index) => on_sstv_line_decoded(ctx, line_index),
        DspToUi::SstvImageComplete(image) => on_sstv_image_complete(&ctx.state, image),
        DspToUi::ScannerMutexStopped(reason) => on_scanner_mutex_stopped(ctx, reason),
        DspToUi::AcarsMessage(msg) => on_acars_message(ctx, &msg),
        DspToUi::AcarsChannelStats(ch_stats) => on_acars_channel_stats(ctx, ch_stats),
        DspToUi::AcarsEnabledChanged(result) => on_acars_enabled_changed(ctx, result),
        // Output-writer errors (issue #578). Handler wired in Task 8;
        // stub here keeps the match exhaustive. Surfaces the kind-scoped
        // message as a toast so the user sees misconfigured paths / DNS
        // failures without having to consult the log.
        DspToUi::AcarsOutputError { kind, message } => {
            on_acars_output_error(ctx, kind, &message);
        }
        // Orbcomm decode-tap plumbing (issue #865). Viewer wiring
        // landed in Task 11; a sidebar stats panel is a later task.
        DspToUi::OrbcommEvent(event) => on_orbcomm_event(ctx, &event),
        DspToUi::OrbcommChannelStats(ch_stats) => on_orbcomm_channel_stats(ctx, ch_stats),
        DspToUi::OrbcommEnabledChanged(enabled) => on_orbcomm_enabled_changed(ctx, enabled),
        DspToUi::WefaxLineDecoded(line_index) => on_wefax_line_decoded(ctx, line_index),
        DspToUi::WefaxImageComplete(image) => {
            let overlay = ctx.toast_overlay_weak.clone();
            let saves = ctx.state.wefax_saves.clone();
            on_wefax_image_complete(&ctx.state, image, move |result, chart| {
                wefax_save::report(&overlay, &saves, chart, result);
            });
        }
        DspToUi::WefaxState(wefax_state) => on_wefax_state(ctx, wefax_state),
        // Fax-subcarrier presence detector plumbing (#913): feeds the
        // auto-catch tick driver (`window::wefax`), which reads
        // `state.wefax_present` on its next ~500 ms tick.
        DspToUi::WefaxPresence(present) => on_wefax_presence(ctx, present),
    }
}

/// Confirm edits in DSP order. Never overwrite a newer pending edit or
/// dispatch another retune while rolling the row back after a rejection.
pub(super) fn apply_converter_offset(
    state: &AppState,
    row: &adw::SpinRow,
    requested_hz: f64,
    active_hz: f64,
) {
    const HZ_PER_MHZ: f64 = 1_000_000.0;
    let pending = state.converter_edits_pending.get().saturating_sub(1);
    state.converter_edits_pending.set(pending);
    if sidebar::source_panel::load_source_converter_offset_hz(&state.config).to_bits()
        != active_hz.to_bits()
    {
        sidebar::source_panel::save_source_converter_offset_hz(&state.config, active_hz);
    }
    if pending == 0 && requested_hz.to_bits() != active_hz.to_bits() {
        state.converter_offset_mhz.set(active_hz / HZ_PER_MHZ);
        row.set_value(state.converter_offset_mhz.get());
    }
}

/// Render a `NetworkSinkStatus` into the audio panel's status row.
/// Three states map to three subtitles + colors:
///   - `Active` → "Streaming to host:port (TCP/UDP)"
///   - `Inactive` → "Inactive" (e.g. just switched back to local)
///   - `Error { message }` → "Error: <message>"
///
/// Per issue #247.
pub(super) fn apply_network_sink_status(
    row: &adw::ActionRow,
    status: &sdr_core::NetworkSinkStatus,
) {
    use sdr_core::NetworkSinkStatus;
    let subtitle = match status {
        NetworkSinkStatus::Active { endpoint, protocol } => {
            let proto_label = match protocol {
                sdr_types::Protocol::TcpClient => "TCP",
                sdr_types::Protocol::Udp => "UDP",
            };
            format!("Streaming to {endpoint} ({proto_label})")
        }
        NetworkSinkStatus::Inactive => "Inactive".to_string(),
        NetworkSinkStatus::Error { message } => format!("Error: {message}"),
    };
    row.set_subtitle(&subtitle);
}

/// `adw::Toast::set_timeout(0)` keeps a toast on screen until
/// the user dismisses it or an explicit `dismiss()` fires. Used
/// for the two `ControllerBusy` action toasts — the stakes are
/// high enough (the user has to actively choose between Take-
/// control, Listener, or abandoning the connect) that a
/// time-limited toast would feel like silent retry behavior.
/// Per `CodeRabbit` round 12 on PR #408.
pub(super) const TOAST_TIMEOUT_PERSISTENT: u32 = 0;

/// Short toast timeout in seconds for transient-acknowledgement
/// notices — the `AuthRequired` / `AuthFailed` copy that
/// complements a revealed key-entry row. Long enough to read, short
/// enough to clear without user interaction once the user has
/// moved on to typing. Per `CodeRabbit` round 12 on PR #408.
pub(super) const TOAST_TIMEOUT_SHORT_SECS: u32 = 5;

/// `DspToUi::SourceStopped` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_source_stopped(ctx: &DspEventCtx, image: Option<sdr_radio::lrpt_image::LrptImage>) {
    let DspEventCtx {
        play_button_weak,
        state,
        record_audio_row,
        record_iq_row,
        transcription_enable_row,
        ..
    } = ctx;
    tracing::info!("source stopped");
    state.is_running.set(false);
    crate::lrpt_viewer::LrptImageView::on_source_stop(state, image.as_ref());
    super::satellites::interrupt_on_stop(state, image);
    super::wefax::on_source_stopped(&ctx.tune_ctx);
    // Reset recording and transcription toggles when the source stops.
    record_audio_row.set_active(false);
    record_iq_row.set_active(false);
    transcription_enable_row.set_active(false);
    state.finish_source_stop();
    if let Some(btn) = play_button_weak.upgrade() {
        btn.set_active(state.is_running.get());
    }
}

/// Device-capability sub-dispatcher of [`handle_dsp_message`]: the
/// post-start events describing what the opened hardware can do
/// (name, gain table, rate table, unit list). Grouped so the central
/// dispatcher stays a one-line-per-topic match as source surfaces
/// grow. Per Codacy round 1 on PR #852.
fn on_device_capability_event(ctx: &DspEventCtx, msg: DspToUi) {
    match msg {
        DspToUi::DeviceInfo(info) => on_device_info(ctx, &info),
        DspToUi::IqLossChanged { source_id, lost } => on_iq_loss(ctx, source_id, lost),
        msg @ (DspToUi::GainList { .. } | DspToUi::AirspyGainResult { .. }) => {
            super::source::agc::handle_event(&ctx.state, &ctx.gain_row, &ctx.agc_row, msg);
        }
        msg @ (DspToUi::SampleRateList { .. } | DspToUi::AirspyRateResult { .. }) => {
            super::source::rates::handle_event(&ctx.state, &ctx.sample_rate_row, msg);
        }
        DspToUi::ConverterOffsetApplied {
            requested_hz,
            active_hz,
        } => {
            ctx.spectrum_handle.set_converter_offset(active_hz);
            apply_converter_offset(
                &ctx.state,
                &ctx.converter_offset_row,
                requested_hz,
                active_hz,
            );
        }
        DspToUi::AirspyDeviceList(scan) => {
            if let Err(error) = &scan {
                on_error(ctx, &format!("Airspy discovery failed. {error}"));
            }
            super::source::receiver::refresh(
                &ctx.state,
                &ctx.airspy_device_row,
                scan.as_deref().ok(),
            );
        }
        DspToUi::BiasTeeStatus(status) => super::source::receiver::show_status(
            &ctx.state,
            &ctx.airspy_device_row,
            &ctx.bias_tee_row,
            &status,
        ),
        DspToUi::BiasPreferencesChanged(prefs) => {
            sidebar::source_panel::save_bias_preferences(&ctx.config, &prefs);
        }
        // Log unexpected routing without disrupting the GTK event loop. Only
        // the kind: an event can hold the name of a channel.
        other => tracing::warn!(
            event = %other.kind(),
            "non-capability event routed to on_device_capability_event"
        ),
    }
}

/// Recording ↔ transcription mutex, UI leg: the controller's
/// `stop_transcription` on both recording-start paths is silent (no
/// paired `DspToUi` event), so the enable switch would stay on while
/// the tap is already dead. Flip it off here — `set_active(false)`
/// runs the normal stop path (row unlock, status clear; the
/// `DisableTranscription` re-dispatch is idempotent). Per CR round 2
/// on PR #844.
fn resync_transcription_switch_for_recording(ctx: &DspEventCtx) {
    if ctx.transcription_enable_row.is_active() {
        tracing::info!("recording started — stopping active transcription session");
        ctx.transcription_enable_row.set_active(false);
        if let Some(overlay) = ctx.toast_overlay_weak.upgrade() {
            overlay.add_toast(plain_toast(
                "Transcription stopped — recording and transcription are mutually exclusive",
            ));
        }
    }
}

/// `DspToUi::AudioRecordingStarted` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_audio_recording_started(ctx: &DspEventCtx, path: &std::path::Path) {
    let DspEventCtx {
        state,
        toast_overlay_weak,
        ..
    } = ctx;
    tracing::info!(?path, "audio recording started");
    // Mirror into AppState so is_recording() (used by the
    // close-to-tray Quit confirmation modal) reflects reality.
    // Per #512.
    state.pass_log.audio_started(path);
    state.audio_recording_active.set(true);
    resync_transcription_switch_for_recording(ctx);
    if let Some(overlay) = toast_overlay_weak.upgrade() {
        let name = path
            .file_name()
            .map_or("file".to_string(), |n| n.to_string_lossy().to_string());
        let toast = plain_toast(&format!("Recording audio: {name}"));
        overlay.add_toast(toast);
    }
}

/// `DspToUi::AudioRecordingStopped` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_audio_recording_stopped(ctx: &DspEventCtx) {
    let DspEventCtx {
        state,
        toast_overlay_weak,
        record_audio_row,
        ..
    } = ctx;
    tracing::info!("audio recording stopped");
    // Mirror into AppState. Per #512.
    state.audio_recording_active.set(false);
    record_audio_row.set_active(false);
    if let Some(overlay) = toast_overlay_weak.upgrade() {
        let toast = plain_toast("Audio recording saved");
        overlay.add_toast(toast);
    }
}

/// `DspToUi::IqRecordingStarted` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_iq_recording_started(ctx: &DspEventCtx, path: &std::path::Path) {
    let DspEventCtx {
        state,
        toast_overlay_weak,
        ..
    } = ctx;
    tracing::info!(?path, "IQ recording started");
    resync_transcription_switch_for_recording(ctx);
    // Mirror into AppState so is_recording() (used by the
    // close-to-tray Quit confirmation modal) reflects reality.
    // Per #512.
    state.iq_recording_active.set(true);
    if let Some(overlay) = toast_overlay_weak.upgrade() {
        let name = path
            .file_name()
            .map_or("file".to_string(), |n| n.to_string_lossy().to_string());
        let toast = plain_toast(&format!("Recording IQ: {name}"));
        overlay.add_toast(toast);
    }
}

/// `DspToUi::IqRecordingStopped` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_iq_recording_stopped(ctx: &DspEventCtx, summary: &crate::messages::IqRecordingSummary) {
    let DspEventCtx {
        state,
        toast_overlay_weak,
        record_iq_row,
        ..
    } = ctx;
    tracing::info!("IQ recording stopped");
    // Mirror into AppState. Per #512.
    state.iq_recording_active.set(false);
    record_iq_row.set_active(false);
    if let Some(warning) = summary.warning() {
        on_release_failure(ctx, &warning);
    } else if let Some(overlay) = toast_overlay_weak.upgrade() {
        overlay.add_toast(plain_toast("IQ recording saved"));
    }
}

fn on_iq_loss(
    ctx: &DspEventCtx,
    source_id: crate::messages::SourceSelectionId,
    lost: crate::messages::IqLoss,
) {
    if ctx.state.source_id.get() != source_id {
        return;
    }
    if lost == crate::messages::IqLoss::default() {
        ctx.record_iq_row.set_subtitle("Raw IQ samples to WAV");
    } else {
        ctx.record_iq_row.set_subtitle(&format!(
            "Reported IQ pair losses this session — driver {}, queue {}",
            lost.driver, lost.bridge
        ));
    }
}

/// Auto-open the WEFAX viewer when the user selects WEFAX demod mode.
/// Split out of [`on_demod_mode_changed`] per the 50-NLOC gate (#817).
///
/// Without this, the viewer only ever opened via `Ctrl+Shift+F`
/// (`app.wefax-open`) — and only that action sent
/// `UiToDsp::SetWefaxImage`, which the decode tap needs to start
/// pushing lines into the shared handle — so selecting WEFAX from the
/// mode dropdown silently decoded nothing. Per whole-branch review
/// (Critical). [`crate::wefax_viewer::open_wefax_viewer_if_needed`] is
/// idempotent: it re-presents an already-open viewer rather than
/// duplicating it. Deliberately NOT extended to any other mode.
fn auto_open_wefax_viewer_on_mode_select(
    new_mode: sdr_types::DemodMode,
    parent_provider: &Rc<dyn Fn() -> Option<gtk4::Window>>,
    state: &Rc<AppState>,
) {
    if new_mode == sdr_types::DemodMode::Wefax {
        crate::wefax_viewer::open_wefax_viewer_if_needed(parent_provider, state);
    }
}

/// `DspToUi::DemodModeChanged` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_demod_mode_changed(ctx: &DspEventCtx, new_mode: sdr_types::DemodMode) {
    let DspEventCtx {
        spectrum_handle,
        state,
        toast_overlay_weak,
        radio_panel,
        transcription_enable_row,
        wefax_parent_provider,
        ..
    } = ctx;
    #[cfg(feature = "sherpa")]
    let DspEventCtx {
        auto_break_row,
        auto_break_min_open_row,
        auto_break_tail_row,
        auto_break_min_segment_row,
        model_row,
        ..
    } = ctx;
    tracing::info!(?new_mode, "demod mode changed");

    auto_open_wefax_viewer_on_mode_select(new_mode, wefax_parent_provider, state);

    // Re-run Auto Break row visibility rules with the new mode.
    // The row is only visible when the current mode is NFM AND an
    // offline sherpa model is selected. Task 13 installed the
    // "offline model" check as a signal-chain reaction to model_row
    // changes; this layer adds the NFM gate on top, fired by the
    // demod-mode-change event.
    #[cfg(feature = "sherpa")]
    {
        let is_nfm = new_mode == sdr_types::DemodMode::Nfm;
        let model_idx = model_row.selected() as usize;
        let selected_is_offline = sdr_transcription::SherpaModel::ALL
            .get(model_idx)
            .copied()
            .is_some_and(|m| !m.supports_partials());
        let toggle_visible = is_nfm && selected_is_offline;
        auto_break_row.set_visible(toggle_visible);
        // Timing sliders follow the toggle's visibility AND
        // the "Auto Break is actually ON" mutex. If the toggle
        // itself just got hidden (switched out of NFM), the
        // sliders must hide too.
        let sliders_visible = toggle_visible && auto_break_row.is_active();
        auto_break_min_open_row.set_visible(sliders_visible);
        auto_break_tail_row.set_visible(sliders_visible);
        auto_break_min_segment_row.set_visible(sliders_visible);
    }

    // If a transcription session is currently active, stop it and
    // surface a toast. The band has conceptually changed, so the
    // session must restart from scratch — session config (model,
    // VAD threshold, Auto Break toggle) is preserved; the user
    // clicks Start to resume on the new band.
    if transcription_enable_row.is_active() {
        tracing::info!("stopping active transcription due to demod mode change");
        // Toggling enable_row off triggers the existing stop path
        // (connect_active_notify handler wired elsewhere in window.rs).
        transcription_enable_row.set_active(false);

        if let Some(overlay) = toast_overlay_weak.upgrade() {
            let toast =
                plain_toast("Transcription stopped — demod mode changed. Press Start to resume.");
            overlay.add_toast(toast);
        }
    }

    // Mode change shifts the default bandwidth — refresh
    // both the per-field sensitivity AND the floating
    // button's visibility so they track the new mode's
    // default. Per issue #341.
    update_bandwidth_reset_sensitivity(radio_panel, state);
    update_vfo_reset_button_visibility(radio_panel, spectrum_handle, state);
    // Retune the bandwidth row's allowed range to the
    // new mode's [min, max] so the user can't dial a
    // value the demod will silently reject. Helper
    // self-suppresses around its auto-clamp — see issue
    // #505 + CR round 1 on PR #548 for why.
    update_bandwidth_row_range_for_mode(radio_panel, spectrum_handle, state, new_mode);
}

/// `DspToUi::BandwidthChanged` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_bandwidth_changed(ctx: &DspEventCtx, bw: f64) {
    let DspEventCtx {
        spectrum_handle,
        state,
        radio_panel,
        ..
    } = ctx;
    // DSP-confirmed bandwidth change. Update BOTH the
    // Radio panel's spin row AND the spectrum's visible
    // VFO width so they stay in lockstep with the active
    // filter regardless of where the change originated:
    //
    // - VFO drag on the spectrum: the drag handler
    //   already mutated `vfo_state.bandwidth_hz` inline
    //   for instant visual feedback, so the
    //   `set_vfo_bandwidth` below is a redundant
    //   confirm. Cheap.
    // - Radio panel `AdwSpinRow` / reset button /
    //   scanner retune / mode switch: those paths only
    //   sent the `SetBandwidth` command. Without the
    //   spectrum update here, the visible VFO width
    //   stays at whatever the previous drag put it at
    //   — which was issue #504.
    //
    // Set the `suppress_bandwidth_notify` flag around
    // the spin row's `set_value` so its
    // `connect_value_notify` handler knows this update
    // is DSP-originated and doesn't dispatch a redundant
    // `UiToDsp::SetBandwidth` back to the controller.
    // Restored after the set_value returns so
    // user-originated edits from the next event loop tick
    // are dispatched normally.
    state.suppress_bandwidth_notify.set(true);
    radio_panel.bandwidth_row.set_value(bw);
    state.suppress_bandwidth_notify.set(false);
    spectrum_handle.set_vfo_bandwidth(bw);
}

fn on_tune_result(
    ctx: &super::TuneCtx,
    id: u64,
    result: Result<(), crate::messages::TuneRejection>,
) {
    match result {
        Ok(()) => on_tune_accepted(ctx, id),
        Err(held) => on_tune_rejected(ctx, id, held.requested_hz, held.center_hz, held.vfo_hz),
    }
}

fn on_tune_accepted(ctx: &super::TuneCtx, id: u64) {
    let Some(request) = ctx.state.pending_tune.get() else {
        return;
    };
    if request.id == id {
        ctx.state.pending_tune.set(None);
    }
    super::wefax::manual_tune_accepted(ctx, id, request);
}

fn on_tune_rejected(ctx: &super::TuneCtx, id: u64, requested_hz: f64, center_hz: f64, vfo_hz: f64) {
    // A handoff can snapshot this request before GTK reads the refusal.
    // Correct each matching snapshot independently of the current dial.
    let state = &ctx.state;
    state.update_wefax_return(|saved| saved.reject_tune(id, center_hz, vfo_hz));
    state
        .auto_recorder
        .borrow_mut()
        .reject_tune(id, center_hz, vfo_hz);
    let Some(vfo_hz) = state
        .pending_tune
        .get()
        .and_then(|r| r.restored_offset(id, vfo_hz))
    else {
        return;
    };
    // The request has completed even if a later handoff owns the dial.
    state.pending_tune.set(None);
    if state.center_frequency.get().to_bits() != requested_hz.to_bits() {
        return;
    }
    if super::wefax::restore_after_manual_rejection(ctx) {
        return;
    }
    ctx.state.center_frequency.set(center_hz);
    ctx.spectrum_handle.set_center_frequency(center_hz);
    ctx.radio_panel
        .update_distance_frequency(center_hz + vfo_hz);
    on_vfo_offset_changed(ctx, vfo_hz);
}

fn on_vfo_reply(ctx: &super::TuneCtx, offset: f64) {
    if ctx.state.finish_vfo_request() {
        on_vfo_offset_changed(ctx, offset);
    }
}

fn on_vfo_adjusted(ctx: &super::TuneCtx, offset: f64) {
    if !ctx.state.vfo_pending() {
        ctx.state.last_doppler_target_hz.set(None);
        on_vfo_offset_changed(ctx, offset);
    }
}

/// Mirror an offset from the receiver or a reconciled tune.
fn on_vfo_offset_changed(ctx: &super::TuneCtx, offset: f64) {
    let super::TuneCtx {
        spectrum_handle,
        state,
        status_bar,
        radio_panel,
        freq_selector,
        ..
    } = ctx;
    // A center tune can reset the offset, and the DSP can clamp a
    // gesture to its reachable span. Use the same value for the dial,
    // Doppler and WEFAX. Keep gesture bookkeeping separate so echoes
    // leave the manual rollback and WEFAX return tune intact.
    state.last_dispatched_vfo_offset_hz.set(offset);
    spectrum_handle.set_vfo_offset(offset);
    let tuned = state.center_frequency.get() + offset;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let tuned_u64 = tuned.max(0.0) as u64;
    freq_selector.set_frequency(tuned_u64);
    status_bar.update_frequency(tuned);
    // Offset change is one of the two inputs to the
    // floating reset button's visibility — refresh it so
    // clicking reset hides the button and a subsequent
    // user drag re-shows it. Per issue #341.
    update_vfo_reset_button_visibility(radio_panel, spectrum_handle, state);
}

/// `DspToUi::RtlTcpConnectionState` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_rtl_tcp_connection_state(ctx: &DspEventCtx, conn_state: &sdr_types::RtlTcpConnectionState) {
    let DspEventCtx {
        state,
        status_bar,
        rtl_tcp_status_row_weak,
        rtl_tcp_disconnect_button_weak,
        rtl_tcp_retry_button_weak,
        ..
    } = ctx;
    tracing::debug!(?conn_state, "rtl_tcp connection state");
    if super::wefax::on_connection_change(&ctx.tune_ctx, conn_state) {
        on_error(
            ctx,
            "WEFAX scan interrupted. Reconnect with tuner control and try again.",
        );
    }
    // Upgrade all three weak refs atomically; any missing
    // widget means the window's gone, so we drop the event
    // rather than render a ghost status row.
    if let (Some(status_row), Some(disconnect), Some(retry)) = (
        rtl_tcp_status_row_weak.upgrade(),
        rtl_tcp_disconnect_button_weak.upgrade(),
        rtl_tcp_retry_button_weak.upgrade(),
    ) {
        apply_rtl_tcp_connection_state(&status_row, &disconnect, &retry, conn_state);
    }
    // #396 toast surface: fire toast + manipulate widgets
    // on the EDGE of every transition into a role-denial
    // terminal state (or into Connected from one of those
    // states, for the keyring save path). Edge detection
    // uses a u8-discriminant cell on AppState so we don't
    // re-fire the toast on every same-state republish.
    let prev_disc = state.last_rtl_tcp_state_disc.get();
    let now_disc = crate::state::rtl_tcp_state_discriminant(conn_state);
    if prev_disc != now_disc {
        state.last_rtl_tcp_state_disc.set(now_disc);
        handle_rtl_tcp_state_toast(conn_state, prev_disc, ctx);
    }
    // Status-bar role badge (#396) — show the role the
    // SERVER admitted us into, never the role the user
    // requested. Pre-CodeRabbit round 1 on PR #408 the
    // badge was derived from the role-picker selection,
    // which could silently mis-label sessions where the
    // server admitted a different role (e.g. a pre-#392
    // RTLX server that hands every client a Control-
    // equivalent slot without honoring role requests,
    // or a hypothetical future server with
    // role-downgrade semantics). `granted_role` is
    // populated by the extended handshake: `Some(true)`
    // → Controller, `Some(false)` → Listener, `None` →
    // unknown (legacy server, or pre-#392 RTLX build
    // that doesn't write the field). Hide the badge
    // when unknown AND in every non-Connected state.
    status_bar.update_role(rtl_tcp_role_badge(conn_state));
}

/// Map the server-granted role to the status-bar badge: `Some(true)`
/// → Controller, `Some(false)` → Listener, `None`/non-Connected →
/// hidden. Split out of [`on_rtl_tcp_connection_state`] per the
/// 50-NLOC gate (#817).
fn rtl_tcp_role_badge(
    conn_state: &sdr_types::RtlTcpConnectionState,
) -> Option<crate::status_bar::RtlTcpRoleBadge> {
    match conn_state {
        sdr_types::RtlTcpConnectionState::Connected {
            granted_role: Some(true),
            ..
        } => Some(crate::status_bar::RtlTcpRoleBadge::Controller),
        sdr_types::RtlTcpConnectionState::Connected {
            granted_role: Some(false),
            ..
        } => Some(crate::status_bar::RtlTcpRoleBadge::Listener),
        _ => None,
    }
}

/// `DspToUi::AptLine` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_apt_line(state: &AppState, line: &sdr_core::messages::AptLine) {
    state.apt_recording.push_line(line);
    if let Some(view) = state.apt_viewer.borrow().as_ref() {
        view.push_line(line);
    }
}

/// `DspToUi::SstvVisDetected` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_sstv_vis_detected(
    ctx: &DspEventCtx,
    mode_label: &'static str,
    start: sdr_core::messages::SstvImageStart,
) {
    let DspEventCtx { state, .. } = ctx;
    // The decoder identified an SSTV mode from a fresh VIS
    // header. Surface it in the viewer's title so the user
    // can see whether they're getting PD120 / PD180 / PD240
    // (or a future slowrx mode) without having to read
    // `tracing::info!` in the journal. No-op when the
    // viewer isn't open. Per epic #472 mode-display
    // follow-up.
    if let Some(view) = state.sstv_viewer.borrow().as_ref() {
        view.set_mode_label(&crate::sstv_viewer::sstv_mode_subtitle(mode_label, start));
    }
}

/// `DspToUi::SstvLineDecoded` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_sstv_line_decoded(ctx: &DspEventCtx, _line_index: u32) {
    let DspEventCtx { state, .. } = ctx;
    // A new SSTV scan line has arrived — refresh the open
    // viewer (if any) from the shared SstvImage handle.
    // The viewer polls the handle via `update_from_handle`
    // which reads whatever the DSP tap has written since
    // the last call.  When no viewer is open we silently
    // drop, mirroring APT semantics above.
    if let Some(view) = state.sstv_viewer.borrow().as_ref() {
        view.update_from_handle(&state.sstv_image.handle());
    }
}

/// `DspToUi::SstvImageComplete` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_sstv_image_complete(state: &AppState, image: sdr_radio::sstv_image::CompletedSstvImage) {
    // The last line notification can arrive after the DSP drained the handle.
    if let Some(view) = state.sstv_viewer.borrow().as_ref() {
        view.finish_image(&image);
    }
    // Even frames superseded in the viewer belong in the automatic pass save.
    let (width, height) = (image.width, image.height);
    let frames = state.sstv_completed_images.borrow();
    frames.borrow_mut().push(image);
    tracing::info!(
        width,
        height,
        "SSTV image complete; {} in buffer",
        frames.borrow().len()
    );
}

/// `DspToUi::WefaxLineDecoded` arm of [`handle_dsp_message`], split
/// out per the 50-NLOC gate (#817). Mirrors [`on_sstv_line_decoded`].
fn on_wefax_line_decoded(ctx: &DspEventCtx, _line_index: u32) {
    let DspEventCtx { state, .. } = ctx;
    // A new WEFAX scan line has arrived — refresh the open viewer
    // (if any) from the shared WefaxImage handle. When no viewer is
    // open we silently drop, mirroring APT/SSTV semantics above.
    if let Some(view) = state.wefax_viewer.borrow().as_ref() {
        view.update_from_handle(&state.wefax_image.handle());
    }
}

/// The decoder can drain the handle before GTK processes the final line.
/// Catch up from the owned pixels only if this is still the latest chart.
pub(super) fn on_wefax_image_complete(
    state: &AppState,
    image: sdr_radio::wefax_image::CompletedWefaxImage,
    report: impl FnOnce(wefax_save::Outcome, wefax_save::Chart) + 'static,
) {
    let latest = image.is_latest();
    let current = image.is_current_reception();
    let chart = std::sync::Arc::new(sdr_radio::wefax_image::WefaxSnapshot {
        width: image.width,
        height: image.height,
        pixels: image.pixels,
    });
    if latest
        && !state.satellite_owns_receiver()
        && let Some(view) = state.wefax_viewer.borrow().as_ref()
    {
        view.finish_chart(&chart);
    }
    // Dispatch before the queued chart's delivery guard drops.
    state
        .wefax_saves
        .save(chart.clone(), move |result| report(result, chart));
    if current {
        state.wefax_catcher.borrow_mut().chart_received();
    }
}

/// `DspToUi::WefaxState` arm of [`handle_dsp_message`], split out
/// per the 50-NLOC gate (#817).
fn on_wefax_state(ctx: &DspEventCtx, wefax_state: sdr_dsp::wefax::WefaxState) {
    let DspEventCtx { state, .. } = ctx;
    // Decoder phase transition (Idle / Phasing / Imaging / Stopped).
    // Surface it in the viewer's title subtitle so the user can see
    // where the decoder is without reading `tracing::info!` in the
    // journal. No-op when the viewer isn't open.
    if let Some(view) = state.wefax_viewer.borrow().as_ref() {
        view.set_state_label(wefax_state);
    }
    // Cache for the next auto-catch `TickCtx` (epic #913, Task 6) and
    // refresh the WEFAX panel's status row immediately rather than
    // waiting up to the tick driver's ~500 ms cadence.
    state.wefax_last_state.set(wefax_state);
    super::wefax::on_decoder_state_changed(state);
}

/// `DspToUi::WefaxPresence` arm of [`handle_dsp_message`] (epic #913,
/// Task 6): cache the edge-triggered fax-subcarrier presence flag for
/// the auto-catch tick driver's next `TickCtx`.
fn on_wefax_presence(ctx: &DspEventCtx, present: bool) {
    ctx.state.wefax_present.set(present);
}

/// `DspToUi::SignalLevel` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_signal_level(ctx: &DspEventCtx, level: f32) {
    let DspEventCtx {
        spectrum_handle,
        state,
        status_bar,
        radio_panel,
        ..
    } = ctx;
    status_bar.update_signal_level(level);
    spectrum_handle.push_signal_level(level);
    // Feed the FSPL distance estimator in the Radio panel
    // (ticket #164). The panel caches the level + current
    // frequency so the display refreshes if the user later
    // tweaks ERP / calibration.
    radio_panel.update_distance_from_signal(level, state.center_frequency.get());
}

/// Keep the old session's warning visible across subsequent source changes.
fn on_release_failure(ctx: &DspEventCtx, message: &str) {
    if let Some(overlay) = ctx.toast_overlay_weak.upgrade() {
        let toast = plain_toast(message);
        toast.set_timeout(TOAST_TIMEOUT_PERSISTENT);
        toast.set_priority(adw::ToastPriority::High);
        overlay.add_toast(toast);
    }
}

/// `DspToUi::WefaxTuneResult` arm of [`handle_dsp_message`].
fn on_wefax_tune(ctx: &DspEventCtx, id: u64, result: Result<(), String>, told: bool) {
    let finished = super::wefax::finish_tune(&ctx.tune_ctx, id, result);
    on_handoff_reply(ctx, finished, told);
}

/// Show why a WEFAX or satellite tune failed, unless the user has been
/// `told`: a lost connection has a message of its own.
fn on_handoff_reply(ctx: &DspEventCtx, finished: Result<(), String>, told: bool) {
    match finished {
        Err(message) if !told => on_error(ctx, &message),
        _ => {}
    }
}

/// `DspToUi::Error` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_error(ctx: &DspEventCtx, err_msg: &str) {
    let DspEventCtx {
        toast_overlay_weak, ..
    } = ctx;
    tracing::warn!(error = %err_msg, "DSP error");
    if let Some(overlay) = toast_overlay_weak.upgrade() {
        let toast = plain_toast(err_msg);
        overlay.add_toast(toast);
    }
}

/// `DspToUi::SampleRateChanged` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_sample_rate_changed(ctx: &DspEventCtx, rate: f64) {
    let DspEventCtx { status_bar, .. } = ctx;
    // A scan over channels of different modes sends this at each hop.
    tracing::debug!(effective_sample_rate = rate, "sample rate changed");
    status_bar.update_sample_rate(rate);
}

/// `DspToUi::DisplayBandwidth` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_display_bandwidth(ctx: &DspEventCtx, raw_rate: f64) {
    let DspEventCtx {
        spectrum_handle, ..
    } = ctx;
    tracing::info!(raw_sample_rate = raw_rate, "display bandwidth updated");
    spectrum_handle.set_display_bandwidth(raw_rate);
}

/// `DspToUi::DeviceInfo` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_device_info(_ctx: &DspEventCtx, info: &str) {
    tracing::info!(device_info = %info, "device info received");
}

/// `DspToUi::CtcssSustainedChanged` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_ctcss_sustained_changed(ctx: &DspEventCtx, sustained: bool) {
    let DspEventCtx { radio_panel, .. } = ctx;
    tracing::debug!(sustained, "CTCSS sustained-gate edge");
    radio_panel.set_ctcss_sustained(sustained);
}

/// `DspToUi::VoiceSquelchOpenChanged` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_voice_squelch_open_changed(ctx: &DspEventCtx, open: bool) {
    let DspEventCtx { radio_panel, .. } = ctx;
    tracing::debug!(open, "voice squelch gate edge");
    radio_panel.set_voice_squelch_open(open);
}

/// `DspToUi::NetworkSinkStatus` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
fn on_network_sink_status(ctx: &DspEventCtx, status: &sdr_core::sink_slot::NetworkSinkStatus) {
    let DspEventCtx {
        network_sink_status_row_weak,
        ..
    } = ctx;
    tracing::debug!(?status, "network sink status");
    if let Some(row) = network_sink_status_row_weak.upgrade() {
        apply_network_sink_status(&row, status);
    }
}
