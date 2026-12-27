//! Scanner-side `DspToUi` handlers: active-channel mirror (widgets +
//! gate rows), scanner state, empty-rotation, and the mutex-stop
//! toast. Split out of `window/dsp_events.rs` per the Codacy
//! 500-NLOC file gate on PR #844.

use gtk4::prelude::*;
use libadwaita::prelude::*;

use super::super::{
    DspToUi, clear_scanner_active_channel_ui, header, plain_toast, sidebar,
    update_bandwidth_row_range_for_mode,
};
use super::DspEventCtx;
use crate::state::{ScannerStop, ScannerTarget};

/// `DspToUi::ScannerActiveChannelChanged` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
pub(super) fn on_scanner_active_channel_changed(ctx: &DspEventCtx, msg: DspToUi) {
    let DspToUi::ScannerActiveChannelChanged {
        key,
        freq_hz,
        demod_mode,
        bandwidth,
        name,
        ctcss,
        voice_squelch,
    } = msg
    else {
        return;
    };
    let DspEventCtx {
        spectrum_handle,
        state,
        scanner_panel,
        ..
    } = ctx;
    // Cache the active channel key for the lockout button
    // click handler in `connect_scanner_panel`. Written
    // before the widget sync below so a racing user click
    // during this frame sees the latest key.
    state
        .scanner_target
        .replace(key.clone().map(ScannerTarget::Tuned));
    // Buffer the channel name + hop time for lazy marker
    // emission. The transcription text-event handler will
    // consume this when the next transcribed line arrives
    // — that way markers only appear when there's actual
    // audio to attribute. If the scanner hops past a quiet
    // channel before any text fires, the next channel's
    // name overwrites the buffer and the silent channel
    // never gets a marker. If transcription is off, no
    // text events fire at all, so the buffered hop simply
    // stays unconsumed (gets overwritten on each hop) and
    // no markers ever appear in the panel. The hop time
    // is captured here (`jiff::Timestamp::now()`) — not at
    // render time — so the marker reflects when the
    // scanner actually switched, even if the transcription
    // backend lags by a few seconds. Per issue #517 +
    // initial-smoke feedback on PR #558 + CodeRabbit
    // round 1 on PR #558.
    *state.pending_channel_marker.borrow_mut() =
        key.as_ref().map(|_| (jiff::Timestamp::now(), name.clone()));
    if key.is_some() {
        // Update the cached tuning state so downstream
        // reads (bandwidth notify's status-bar rewrite,
        // Add / Save Bookmark, anything else that reads
        // `state.center_frequency` / `state.demod_mode`)
        // see the scanner's current channel, not the
        // channel the user last tuned manually.
        #[allow(clippy::cast_precision_loss)]
        let freq_f64 = freq_hz as f64;
        state.center_frequency.set(freq_f64);
        end_previous_pass(ctx);
        state.last_dispatched_vfo_offset_hz.set(0.0);
        // Push the active-channel context to the
        // scanner-axis lock — drives the highlight
        // band over the channel's bandwidth and the
        // narrow-FFT projection into the locked X
        // axis. No-op when the lock isn't engaged.
        // Per issue #516.
        spectrum_handle.set_scanner_active_channel(freq_f64, bandwidth);

        sync_scanner_channel_widgets(ctx, freq_hz, demod_mode, bandwidth, &name);
        sync_scanner_channel_gates(
            ctx,
            Some((ctcss.unwrap_or(sdr_radio::af_chain::CtcssMode::Off), false)),
            voice_squelch.map(|mode| (mode, false)),
        );
        scanner_panel.lockout_row.set_visible(true);
    } else {
        // Scanner went idle but lock stays engaged
        // (between rotations or before engine flips
        // back to Idle). Drop the active-channel
        // context so the highlight band + narrow-data
        // projection clear; wide axis stays pinned.
        // Per `CodeRabbit` round 1 on PR #562.
        spectrum_handle.clear_scanner_active_channel();
        clear_scanner_active_channel_ui(scanner_panel, state);
    }
}

/// A failed hop changes the scanner's lockout target only. Keep the
/// receiver's previous frequency, filter and mode until a tune succeeds.
pub(super) fn on_scanner_retune_failed(
    state: &crate::state::AppState,
    panel: &sidebar::scanner_panel::ScannerPanel,
    spectrum: &crate::spectrum::SpectrumHandle,
    key: sdr_scanner::ChannelKey,
) {
    let message = format!("Tune failed — {}", key.name);
    state
        .scanner_target
        .replace(Some(ScannerTarget::Rejected(key)));
    state.pending_channel_marker.take();
    spectrum.clear_scanner_active_channel();
    panel.active_channel_row.set_subtitle(&message);
    panel.lockout_row.set_visible(true);
}

/// Widget half of [`on_scanner_active_channel_changed`]: mirror the
/// scanner's channel into the header selector, spectrum, status bar,
/// demod dropdown, and bandwidth row (notify handlers suppressed so
/// the retune doesn't ricochet back into commands). Split out per
/// the 50-NLOC gate (#817).
fn sync_scanner_channel_widgets(
    ctx: &DspEventCtx,
    freq_hz: u64,
    demod_mode: sdr_types::DemodMode,
    bandwidth: f64,
    name: &str,
) {
    let DspEventCtx {
        spectrum_handle,
        status_bar,
        scanner_panel,
        freq_selector,
        ..
    } = ctx;
    #[allow(clippy::cast_precision_loss)]
    let freq_f64 = freq_hz as f64;
    scanner_panel.active_channel_row.set_subtitle(&format!(
        "{} — {}",
        name,
        sidebar::navigation_panel::format_frequency(freq_hz),
    ));
    // Sync every widget that mirrors the current tune.
    // The selector's `set_frequency` does NOT fire its
    // own callback, so no SetFrequency bounces back.
    freq_selector.set_frequency(freq_hz);
    spectrum_handle.set_center_frequency(freq_f64);
    status_bar.update_frequency(freq_f64);
    sync_scanner_mode(ctx, demod_mode, bandwidth);
}

fn sync_scanner_mode(ctx: &DspEventCtx, demod_mode: sdr_types::DemodMode, bandwidth: f64) {
    let DspEventCtx {
        state,
        status_bar,
        demod_dropdown,
        radio_panel,
        spectrum_handle,
        ..
    } = ctx;
    state.demod_mode.set(demod_mode);
    let label = header::demod_selector::demod_mode_label(demod_mode);
    status_bar.update_demod(label, bandwidth);
    // Programmatic updates of the demod dropdown +
    // bandwidth row — suppress the notify handlers so
    // the scanner's retune doesn't ricochet back into
    // `SetDemodMode` / `SetBandwidth` commands.
    let previous = state.suppress_demod_notify.replace(true);
    if let Some(idx) = header::demod_selector::demod_mode_to_index(demod_mode) {
        demod_dropdown.set_selected(idx);
    }
    state.suppress_demod_notify.set(previous);
    // Mode-specific row visibility (WFM stereo,
    // FM-IF-NR, etc.) is normally driven by the
    // dropdown's `connect_selected_notify` handler,
    // which we just suppressed. Call it directly so
    // the radio panel reflects the scanner's channel
    // instead of the previous mode's row set.
    radio_panel.apply_demod_visibility(demod_mode);
    // Retune the bandwidth row's range to the new
    // mode BEFORE the set_value below — otherwise a
    // scanner channel with bandwidth outside the
    // previous mode's range would be silently
    // clamped here and the displayed value would
    // drift from the actually-applied filter (#505).
    // The helper self-suppresses around its own
    // auto-clamp, so we don't need to wrap that call
    // in the suppress flag — only the explicit
    // `set_value` for the scanner-supplied bandwidth
    // below needs suppression. Per `CodeRabbit`
    // round 1 on PR #548.
    sync_scanner_bandwidth(radio_panel, spectrum_handle, state, demod_mode, bandwidth);
}

fn sync_scanner_bandwidth(
    radio_panel: &sidebar::radio_panel::RadioPanel,
    spectrum: &crate::spectrum::SpectrumHandle,
    state: &crate::state::AppState,
    mode: sdr_types::DemodMode,
    bandwidth: f64,
) {
    update_bandwidth_row_range_for_mode(radio_panel, spectrum, state, mode);
    let previous = state.suppress_bandwidth_notify.replace(true);
    radio_panel.bandwidth_row.set_value(bandwidth);
    state.suppress_bandwidth_notify.set(previous);
    spectrum.set_vfo_bandwidth(radio_panel.bandwidth_row.value());
}

/// CTCSS / voice-squelch half of [`on_scanner_active_channel_changed`]
/// — keeps Add/Save Bookmark honest for the channel the scanner landed
/// on. Split out per the 50-NLOC gate (#817).
fn sync_scanner_channel_gates(
    ctx: &DspEventCtx,
    ctcss: Option<(sdr_radio::af_chain::CtcssMode, bool)>,
    voice_squelch: Option<(sdr_dsp::voice_squelch::VoiceSquelchMode, bool)>,
) {
    let radio = &ctx.radio_panel;
    // Gate notifications normally issue DSP commands. A mirror must
    // never queue those behind a bookmark or a newer scanner hop.
    let previous = ctx.state.suppress_gate_notify.replace(true);
    if let Some((mode, sustained)) = ctcss {
        let idx = sidebar::radio_panel::RadioPanel::ctcss_index_from_mode(mode);
        radio.ctcss_row.set_selected(idx);
        radio.set_ctcss_sustained(sustained);
    }
    if let Some((mode, open)) = voice_squelch {
        let idx = sidebar::radio_panel::RadioPanel::voice_squelch_index_from_mode(mode);
        radio.voice_squelch_row.set_selected(idx);
        radio.apply_voice_squelch_mode_ui(mode);
        radio.set_voice_squelch_open(open);
    }
    ctx.state.suppress_gate_notify.set(previous);
}

/// Discard the previous pass without restoring its reference onto the
/// scanner channel, even if it happens to match the same downlink.
fn end_previous_pass(ctx: &DspEventCtx) {
    ctx.state.last_doppler_target_hz.set(None);
    if ctx.state.doppler_tracker.borrow_mut().set_active(None) {
        ctx.status_bar.update_doppler(None);
    }
}

/// A late successful hop changed the receiver before the stop. Mirror
/// only settings inherited by subsequent commands, without reviving its
/// scanner labels, lockout target, transcript marker or Doppler state.
pub(super) fn on_scanner_stopped(ctx: &DspEventCtx, tune: crate::messages::ScannerTune) {
    let state = &ctx.state;
    let voice = (tune.voice_squelch, tune.voice_squelch_open);
    let edits = match state.scanner_handoff.finish() {
        None => return,
        Some(ScannerStop::InheritVoice) => {
            sync_scanner_channel_gates(ctx, None, Some(voice));
            return;
        }
        Some(ScannerStop::Reconcile(edits)) => edits,
    };
    if !edits.center {
        end_previous_pass(ctx);
        state.center_frequency.set(tune.center_hz);
        ctx.spectrum_handle.set_center_frequency(tune.center_hz);
    }
    // The hop can consume the only VFO reset echo. A later center tune
    // inherits that reset unless a new gesture or pass owns the offset.
    if !edits.offset && state.doppler_tracker.borrow().active().is_none() {
        state.last_dispatched_vfo_offset_hz.set(tune.vfo_hz);
    }
    if !edits.center {
        let offset = state.last_dispatched_vfo_offset_hz.get();
        ctx.radio_panel
            .update_distance_frequency(tune.center_hz + offset);
        super::on_vfo_offset_changed(&ctx.tune_ctx, offset);
    }
    if !edits.mode {
        let bandwidth = if edits.bandwidth {
            ctx.radio_panel.bandwidth_row.value()
        } else {
            tune.bandwidth
        };
        sync_scanner_mode(ctx, tune.mode, bandwidth);
    }
    sync_scanner_channel_gates(
        ctx,
        (!edits.ctcss).then_some((tune.ctcss, tune.ctcss_sustained)),
        (!edits.voice).then_some(voice),
    );
}

/// `DspToUi::ScannerStateChanged` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
pub(super) fn on_scanner_state_changed(
    ctx: &DspEventCtx,
    scanner_state: sdr_scanner::ScannerState,
) {
    let DspEventCtx { scanner_panel, .. } = ctx;
    let label = match scanner_state {
        sdr_scanner::ScannerState::Idle => "Off",
        sdr_scanner::ScannerState::Retuning => "Scanning…",
        sdr_scanner::ScannerState::Dwelling => "Dwelling…",
        sdr_scanner::ScannerState::Listening => "Listening",
        sdr_scanner::ScannerState::Hanging => "Hang…",
    };
    scanner_panel.state_row.set_subtitle(label);
}

/// `DspToUi::ScannerEmptyRotation` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
pub(super) fn on_scanner_empty_rotation(ctx: &DspEventCtx) {
    let DspEventCtx {
        state,
        toast_overlay_weak,
        scanner_panel,
        ..
    } = ctx;
    tracing::info!("scanner rotation empty");
    if let Some(overlay) = toast_overlay_weak.upgrade() {
        overlay.add_toast(plain_toast(
            "Scanner has no active channels (all locked or disabled)",
        ));
    }
    // Engine is already back to Idle — drop the master
    // switch to match. Use `set_active(false)` (NOT
    // `set_state(false)`): per GtkSwitch semantics,
    // `set_state` only fires `notify::state` and leaves
    // `active` decoupled, so the master switch's
    // `connect_active_notify` handler — which now also
    // tears down the scanner-axis lock + Display panel
    // status row (#516) — wouldn't run. `set_active`
    // updates both properties and fires `notify::active`,
    // dispatching a redundant `SetScannerEnabled(false)`
    // (idempotent at the engine — scanner's already
    // Idle) AND triggering the lock teardown. Per
    // `CodeRabbit` round 3 on PR #562.
    scanner_panel.master_switch.set_active(false);
    // Clear the active-channel surfaces locally rather
    // than waiting for a separate `ActiveChannelChanged
    // { key: None }` event — the engine sends it today,
    // but relying on that ordering across four stop
    // sites was brittle.
    clear_scanner_active_channel_ui(scanner_panel, state);
}

/// `DspToUi::ScannerMutexStopped` arm of [`handle_dsp_message`], split out per
/// the 50-NLOC gate (#817).
pub(super) fn on_scanner_mutex_stopped(
    ctx: &DspEventCtx,
    reason: sdr_core::messages::ScannerMutexReason,
) {
    let DspEventCtx {
        state,
        toast_overlay_weak,
        scanner_panel,
        ..
    } = ctx;
    tracing::info!(?reason, "scanner mutex stopped");
    // Widget-state sync for recording comes for free via
    // the paired `AudioRecordingStopped` / `IqRecordingStopped`
    // events that `stop_any_recording` emits in the
    // controller. Transcription has no matching stopped
    // event; deactivate the switch here. Scanner sync for
    // the `ScannerStoppedFor*` variants flips the master
    // switch so the sidebar reflects the engine state.
    let message = match reason {
        sdr_core::messages::ScannerMutexReason::RecordingStoppedForScanner => {
            "Recording stopped — Scanner activated"
        }
        sdr_core::messages::ScannerMutexReason::ScannerStoppedForRecording => {
            // `set_active(false)` (NOT `set_state(false)`)
            // so `connect_active_notify` fires and tears
            // down the scanner-axis lock + status row.
            // See `ScannerEmptyRotation` for the full
            // rationale. Per `CodeRabbit` round 3 on
            // PR #562.
            scanner_panel.master_switch.set_active(false);
            clear_scanner_active_channel_ui(scanner_panel, state);
            "Scanner stopped — recording started"
        }
    };
    if let Some(overlay) = toast_overlay_weak.upgrade() {
        overlay.add_toast(plain_toast(message));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{adw, handle_dsp_message, test_support};
    use super::*;
    use crate::messages::UiToDsp;

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_scanner_offset_follows_only_successful_hops() {
        adw::init().expect("GTK display");
        let (tune, rx) = test_support::receiver();
        let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
        let key = sdr_scanner::ChannelKey {
            name: "Simplex".into(),
            frequency_hz: 146_520_000,
        };
        ctx.state.center_frequency.set(145_000_000.0);
        ctx.spectrum_handle.set_center_frequency(145_000_000.0);
        ctx.state.note_vfo_request(-20_000.0);
        let tracker = &ctx.state.doppler_tracker;
        assert!(
            tracker
                .borrow_mut()
                .set_active(Some(sdr_sat::KNOWN_SATELLITES[0]))
        );
        tracker.borrow_mut().set_user_reference_offset_hz(500.0);
        handle_dsp_message(DspToUi::VfoOffsetChanged(-20_000.0), &ctx);
        handle_dsp_message(DspToUi::ScannerRetuneFailed(key.clone()), &ctx);
        assert_eq!(ctx.freq_selector.frequency(), 144_980_000);
        assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), -20_000.0);
        assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), -20_000.0);
        assert_eq!(tracker.borrow().user_reference_offset_hz(), 500.0);

        handle_dsp_message(DspToUi::VfoOffsetAdjusted(0.0), &ctx);
        handle_dsp_message(
            DspToUi::ScannerActiveChannelChanged {
                freq_hz: key.frequency_hz,
                name: key.name.clone(),
                key: Some(key),
                demod_mode: sdr_types::DemodMode::Nfm,
                bandwidth: 12_500.0,
                ctcss: None,
                voice_squelch: None,
            },
            &ctx,
        );
        assert_eq!(ctx.freq_selector.frequency(), 146_520_000);
        assert_eq!(ctx.state.center_frequency.get(), 146_520_000.0);
        assert_eq!(ctx.spectrum_handle.center_frequency(), 146_520_000.0);
        assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 0.0);
        assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 0.0);
        assert!(tracker.borrow().active().is_none());
        assert_eq!(tracker.borrow().user_reference_offset_hz(), 0.0);
        assert!(
            !rx.try_iter()
                .any(|cmd| matches!(cmd, UiToDsp::SetVfoOffset(_) | UiToDsp::Tune { .. }))
        );
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_scanner_transition_updates_the_row_and_spectrum_lock() {
        use sdr_types::DemodMode;
        libadwaita::init().expect("libadwaita init");
        let (tx, rx) = std::sync::mpsc::channel();
        let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
        let state = crate::state::AppState::new_shared(tx.clone(), std::sync::Arc::new(config));
        let radio = sidebar::build_radio_panel();
        let (_widget, spectrum) = crate::spectrum::build_spectrum_view(tx);
        sync_scanner_bandwidth(&radio, &spectrum, &state, DemodMode::Lrpt, 144_000.0);
        assert!(spectrum.bandwidth_locked());
        let row = &radio.bandwidth_row;
        assert!((row.value() - 144_000.0).abs() < f64::EPSILON);
        assert!((row.adjustment().lower() - 144_000.0).abs() < f64::EPSILON);
        assert!((row.adjustment().upper() - 144_000.0).abs() < f64::EPSILON);
        sync_scanner_bandwidth(&radio, &spectrum, &state, DemodMode::Nfm, 12_500.0);
        assert!(!spectrum.bandwidth_locked());
        assert!((row.value() - 12_500.0).abs() < f64::EPSILON);
        assert!(!state.suppress_bandwidth_notify.get());
        assert!(rx.try_recv().is_err());
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_scanner_failed_hop_redirects_lockout_without_unlocking() {
        libadwaita::init().expect("libadwaita init");
        let (tx, rx) = std::sync::mpsc::channel();
        let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
        let state = crate::state::AppState::new_shared(tx.clone(), std::sync::Arc::new(config));
        let radio = sidebar::build_radio_panel();
        let panel = sidebar::scanner_panel::build_scanner_panel();
        let (_widget, spectrum) = crate::spectrum::build_spectrum_view(tx);
        sync_scanner_bandwidth(
            &radio,
            &spectrum,
            &state,
            sdr_types::DemodMode::Lrpt,
            144_000.0,
        );
        state
            .scanner_target
            .replace(Some(ScannerTarget::Tuned(sdr_scanner::ChannelKey {
                name: "Meteor".into(),
                frequency_hz: 137_900_000,
            })));
        assert!(
            state
                .scanner_target
                .borrow()
                .as_ref()
                .and_then(ScannerTarget::tuned_key)
                .is_some()
        );
        state
            .pending_channel_marker
            .replace(Some((jiff::Timestamp::now(), "Meteor".into())));
        let rejected = sdr_scanner::ChannelKey {
            name: "unavailable".into(),
            frequency_hz: 146_520_000,
        };
        on_scanner_retune_failed(&state, &panel, &spectrum, rejected.clone());
        let target = state.scanner_target.borrow();
        assert_eq!(target.as_ref().map(ScannerTarget::key), Some(&rejected));
        assert!(target.as_ref().and_then(ScannerTarget::tuned_key).is_none());
        assert!(state.pending_channel_marker.borrow().is_none());
        assert_eq!(
            panel.active_channel_row.subtitle().as_deref(),
            Some("Tune failed — unavailable")
        );
        assert!(panel.lockout_row.is_visible());
        assert!(spectrum.bandwidth_locked());
        assert!((radio.bandwidth_row.value() - 144_000.0).abs() < f64::EPSILON);
        assert!(rx.try_recv().is_err());
    }
}
