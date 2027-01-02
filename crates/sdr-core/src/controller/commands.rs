//! Routes each UI command to the module that owns the state it changes.
//!
//! [`UiToDsp`] is one flat enum. The `*_commands!` macros in [`groups`]
//! sort its variants into groups, and each group has one router here.
//! Neither [`handle_command`] nor any router has a wildcard arm, so a new
//! variant does not compile until it is listed in a group and handled by
//! that group's router. A variant listed in two groups does not compile
//! either, because the second listing is an unreachable pattern.

#![allow(
    clippy::unnested_or_patterns,
    reason = "each group macro expands to `A | B`, and the groups are joined with `|`"
)]
#![deny(
    unreachable_patterns,
    reason = "a variant in two groups would build with a warning and be dropped by `misrouted`"
)]

use super::{
    AcarsHandlerOutcome, DspState, DspToUi, SourceType, UiToDsp, acars, activity_log, audio, bias,
    cluster, gain, handle_set_acars_enabled, handle_set_acars_jsonl_enabled,
    handle_set_acars_jsonl_path, handle_set_acars_network_addr, handle_set_acars_network_enabled,
    handle_set_acars_station_id, handle_set_orbcomm_enabled, lrpt, mpsc, radio,
    reset_imaging_decoders, reset_wefax_decoder, scanner, source, sstv, stop_source, transcription,
    wefax,
};
use crate::messages::SourceSelectionId;

#[macro_use]
mod groups;

/// Handle a single UI command.
pub(super) fn handle_command(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    let restart = cluster::before_command(state, dsp_tx, &cmd);
    match cmd {
        source_commands!() => route_source(state, dsp_tx, cmd),
        device_commands!() => route_device(state, dsp_tx, cmd),
        tuner_commands!() => route_tuner(state, dsp_tx, cmd),
        signal_commands!() => route_signal(state, dsp_tx, cmd),
        output_commands!() => route_output(state, dsp_tx, cmd),
        imaging_commands!() => route_imaging(state, dsp_tx, cmd),
        scan_commands!() => route_scan(state, dsp_tx, cmd),
        decoder_commands!() => route_decoder(state, dsp_tx, cmd),
    }
    // Replan only after the command has committed the new settings.
    if let Some((priority, reason)) = restart {
        cluster::start_bookmarks(state, dsp_tx, state.source_id, priority, reason);
    }
    scanner::quiet_levels::after_command(state);
}

/// A router was handed another group's command. [`handle_command`]
/// matches on the same group patterns, so this is a routing-table bug.
/// The command is dropped and logged: the controller thread must not die.
fn misrouted(group: &str) {
    tracing::error!(group, "command reached the wrong router; ignored");
}

fn route_source(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        UiToDsp::Start => source::handle_start(state, dsp_tx),
        UiToDsp::Stop => source::handle_stop(state, dsp_tx, source::Ended::StopCommand),
        UiToDsp::Shutdown(reply) => state.shutdown_reply = Some(reply),
        UiToDsp::Tune { id, freq_hz } => tune(state, dsp_tx, id, freq_hz),
        UiToDsp::TryWefaxTune { id, freq_hz } => {
            source::handle_wefax_tune(state, dsp_tx, id, freq_hz);
        }
        UiToDsp::TrySatelliteTune(freq) => source::handle_satellite_tune(state, dsp_tx, freq),
        UiToDsp::RestoreSatelliteTune(freq) => {
            source::handle_satellite_restore(state, dsp_tx, freq);
        }
        UiToDsp::RestoreSampleRates { rtl_hz, airspy_hz } => {
            source::handle_restore_sample_rates(state, rtl_hz, airspy_hz);
        }
        UiToDsp::SetSampleRate { id, rate_hz } => {
            source::handle_set_sample_rate(state, dsp_tx, id, rate_hz);
        }
        UiToDsp::SetDecimation(ratio) => source::handle_set_decimation(state, dsp_tx, ratio),
        UiToDsp::SetVfoOffset(offset) => set_vfo_offset(state, dsp_tx, offset),
        UiToDsp::SetConverterOffset(offset_hz) => set_converter_offset(state, dsp_tx, offset_hz),
        commands_outside!(source) => misrouted("source"),
    }
}

/// Handle `UiToDsp::Tune`.
fn tune(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, id: u64, freq_hz: f64) {
    source::handle_tune(state, dsp_tx, id, freq_hz);
    radio::publish_squelch_status(state, dsp_tx);
    let _ = dsp_tx.send(DspToUi::VfoOffsetChanged(state.channel.vfo_offset));
}

/// Handle `UiToDsp::SetVfoOffset`.
fn set_vfo_offset(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, offset: f64) {
    source::handle_set_vfo_offset(state, dsp_tx, offset);
    radio::publish_squelch_status(state, dsp_tx);
    let _ = dsp_tx.send(DspToUi::VfoOffsetChanged(state.channel.vfo_offset));
}

/// Handle `UiToDsp::SetConverterOffset`.
fn set_converter_offset(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, offset_hz: f64) {
    source::handle_set_converter_offset(state, dsp_tx, offset_hz);
    radio::publish_squelch_status(state, dsp_tx);
}

fn route_device(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        UiToDsp::SetSourceType { id, source_type } => select_source(state, dsp_tx, id, source_type),
        UiToDsp::SetNetworkConfig {
            hostname,
            port,
            protocol,
        } => source::handle_set_network_config(state, hostname, port, protocol),
        UiToDsp::SetRtlTcpClientConfig {
            requested_role,
            auth_key,
        } => source::handle_set_rtl_tcp_client_config(state, requested_role, auth_key),
        UiToDsp::SetFilePath(path) => source::handle_set_file_path(state, path),
        UiToDsp::SetFileLooping(looping) => source::handle_set_file_looping(state, dsp_tx, looping),
        UiToDsp::SetAirspyUnit(unit) => source::handle_set_airspy_unit(state, dsp_tx, unit),
        UiToDsp::RefreshAirspyDevices => source::handle_refresh_airspy_devices(state, dsp_tx),
        UiToDsp::DisconnectRtlTcp => source::handle_disconnect_rtl_tcp(state, dsp_tx),
        UiToDsp::RetryRtlTcpNow => source::handle_retry_rtl_tcp_now(state, dsp_tx),
        UiToDsp::RetryRtlTcpWithTakeover => {
            source::handle_retry_rtl_tcp_with_takeover(state, dsp_tx);
        }
        commands_outside!(device) => misrouted("device"),
    }
}

/// Handle `UiToDsp::SetSourceType`.
fn select_source(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    id: SourceSelectionId,
    source_type: SourceType,
) {
    state.source_id = id;
    source::handle_set_source_type(state, dsp_tx, source_type);
    if state.source.is_none() {
        state.iq_loss.open(id, dsp_tx, (state.clock)());
    }
}

fn route_tuner(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        UiToDsp::SetDirectSampling(mode) => source::handle_set_direct_sampling(state, dsp_tx, mode),
        UiToDsp::SetOffsetTuning(enabled) => {
            source::handle_set_offset_tuning(state, dsp_tx, enabled);
        }
        UiToDsp::SetRtlAgc(enabled) => source::handle_set_rtl_agc(state, dsp_tx, enabled),
        UiToDsp::SetPpmCorrection(ppm) => source::handle_set_ppm_correction(state, dsp_tx, ppm),
        UiToDsp::RestoreTunerGains {
            rtl_db,
            rtl_agc,
            airspy,
        } => gain::restore(state, rtl_db, rtl_agc, airspy),
        UiToDsp::SetAirspyGain { id, edit } => gain::edit(state, dsp_tx, Some(id), edit),
        UiToDsp::SetGain(gain_db) => source::handle_set_gain(state, dsp_tx, gain_db),
        UiToDsp::SetAgc(enabled) => gain::set_hardware_agc(state, dsp_tx, enabled),
        UiToDsp::SetSoftwareAgc(enabled) => gain::set_software_agc(state, enabled),
        UiToDsp::SetGainByIndex(index) => source::handle_set_gain_by_index(state, dsp_tx, index),
        UiToDsp::RestoreBiasPreferences(preferences) => {
            bias::restore_preferences(state, dsp_tx, preferences);
        }
        UiToDsp::SetBiasTee { receiver, enabled } => {
            bias::toggle(state, dsp_tx, &receiver, enabled);
        }
        commands_outside!(tuner) => misrouted("tuner"),
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "every router takes the command by value; this group's payloads are all `Copy`"
)]
fn route_signal(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        UiToDsp::SetDemodMode(mode) => radio::handle_set_demod_mode(state, dsp_tx, mode),
        UiToDsp::SetBandwidth(bw) => radio::handle_set_bandwidth(state, dsp_tx, bw),
        UiToDsp::SetSquelch(level) => radio::handle_set_squelch(state, level),
        UiToDsp::SetSquelchEnabled(enabled) => radio::handle_set_squelch_enabled(state, enabled),
        UiToDsp::SetAutoSquelch(enabled) => radio::handle_set_auto_squelch(state, enabled),
        UiToDsp::SetDeemphasis(mode) => radio::handle_set_deemphasis(state, dsp_tx, mode),
        UiToDsp::SetNbEnabled(enabled) => radio::handle_set_nb_enabled(state, enabled),
        UiToDsp::SetNbLevel(level) => radio::handle_set_nb_level(state, dsp_tx, level),
        UiToDsp::SetFmIfNrEnabled(enabled) => radio::handle_set_fm_if_nr_enabled(state, enabled),
        UiToDsp::SetWfmStereo(enabled) => radio::handle_set_wfm_stereo(state, enabled),
        UiToDsp::SetHighPass(enabled) => radio::handle_set_high_pass(state, enabled),
        UiToDsp::SetNotchEnabled(enabled) => radio::handle_set_notch_enabled(state, enabled),
        UiToDsp::SetNotchFrequency(freq) => radio::handle_set_notch_frequency(state, freq),
        UiToDsp::SetCtcssMode(mode) => radio::handle_set_ctcss_mode(state, dsp_tx, mode),
        UiToDsp::SetCtcssThreshold(threshold) => {
            radio::handle_set_ctcss_threshold(state, dsp_tx, threshold);
        }
        UiToDsp::SetVoiceSquelchMode(mode) => {
            radio::handle_set_voice_squelch_mode(state, dsp_tx, mode);
        }
        UiToDsp::SetVoiceSquelchThreshold(threshold) => {
            radio::handle_set_voice_squelch_threshold(state, dsp_tx, threshold);
        }
        UiToDsp::SetDcBlocking(enabled) => source::handle_set_dc_blocking(state, enabled),
        UiToDsp::SetIqInversion(enabled) => source::handle_set_iq_inversion(state, dsp_tx, enabled),
        UiToDsp::SetIqCorrection(enabled) => source::handle_set_iq_correction(state, enabled),
        UiToDsp::SetFftSize(size) => source::handle_set_fft_size(state, dsp_tx, size),
        UiToDsp::SetWindowFunction(window) => {
            source::handle_set_window_function(state, dsp_tx, window);
        }
        UiToDsp::SetFftRate(fps) => source::handle_set_fft_rate(state, fps),
        UiToDsp::SetFftEnabled(enabled) => source::handle_set_fft_enabled(state, enabled),
        commands_outside!(signal) => misrouted("signal"),
    }
}

fn route_output(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        UiToDsp::SetVolume(vol) => audio::handle_set_volume(state, vol),
        UiToDsp::SetAudioDevice(node_name) => {
            audio::handle_set_audio_device(state, dsp_tx, &node_name);
        }
        UiToDsp::SetAudioSinkType(new_type) => {
            audio::handle_set_audio_sink_type(state, dsp_tx, new_type);
        }
        UiToDsp::SetNetworkSinkConfig {
            hostname,
            port,
            protocol,
        } => audio::handle_set_network_sink_config(state, dsp_tx, &hostname, port, protocol),
        UiToDsp::StartAudioRecording(path) => {
            audio::handle_start_audio_recording(state, dsp_tx, path);
        }
        UiToDsp::StartSatelliteAudioRecording(path) => {
            audio::handle_start_satellite_audio_recording(state, dsp_tx, path);
        }
        UiToDsp::StopAudioRecording => audio::handle_stop_audio_recording(state, dsp_tx),
        UiToDsp::StartIqRecording(path) => audio::handle_start_iq_recording(state, dsp_tx, path),
        UiToDsp::StopIqRecording => audio::handle_stop_iq_recording(state, dsp_tx),
        UiToDsp::EnableAudioTap(tx) => audio::handle_enable_audio_tap(state, tx),
        UiToDsp::DisableAudioTap => audio::handle_disable_audio_tap(state),
        UiToDsp::EnableTranscription(tx) => {
            transcription::handle_enable_transcription(state, dsp_tx, tx);
        }
        UiToDsp::DisableTranscription => transcription::handle_disable_transcription(state),
        commands_outside!(output) => misrouted("output"),
    }
}

fn route_imaging(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        UiToDsp::SetLrptImage(image) => lrpt::handle_set_lrpt_image(state, image),
        UiToDsp::SetLrptDownlink(downlink) => lrpt::handle_set_lrpt_downlink(state, downlink),
        UiToDsp::BeginLrptPass { image, from_wefax } => {
            lrpt::handle_begin_lrpt_pass(state, &image, from_wefax);
        }
        UiToDsp::FinalizeLrptPass => lrpt::handle_finalize_lrpt_pass(state, dsp_tx),
        UiToDsp::ClearLrptImage => lrpt::handle_clear_lrpt_image(state),
        UiToDsp::SetSstvImage(handle) => sstv::handle_set_sstv_image(state, handle),
        UiToDsp::ClearSstvImage => sstv::handle_clear_sstv_image(state),
        UiToDsp::SetWefaxImage(handle) => wefax::handle_set_wefax_image(state, handle),
        UiToDsp::ClearWefaxImage => wefax::handle_clear_wefax_image(state),
        UiToDsp::ResetWefaxDecoder => reset_wefax_decoder(state),
        UiToDsp::ResetImagingDecoders => reset_between_passes(state),
        commands_outside!(imaging) => misrouted("imaging"),
    }
}

/// Handle `UiToDsp::ResetImagingDecoders`.
fn reset_between_passes(state: &mut DspState) {
    // Between-pass reset for the auto-record flow when
    // the source stays open across pass boundaries
    // (`was_running == true` pre-AOS keeps `set_playing`
    // engaged at LOS, so the source-stop path doesn't
    // run and `cleanup`'s reset never fires). Without
    // this, the LRPT pipeline's internal
    // `ImageAssembler` retains every previous pass's
    // pixels (~6 MB per channel per pass) and the APT
    // decoder's accumulator + ready queue grow
    // monotonically. Same field reset as `cleanup`,
    // factored out into `reset_imaging_decoders` so
    // both call sites stay in lockstep. Per issue #544.
    tracing::info!("auto-record: imaging decoders reset between passes");
    activity_log::images_ended(state, activity_log::BETWEEN_PASSES);
    reset_imaging_decoders(state);
}

fn route_scan(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        // --- Scanner (#317) ---
        UiToDsp::SetScannerEnabled(enabled) => {
            scanner::handle_scanner_switch(state, dsp_tx, enabled);
        }
        UiToDsp::UpdateScannerChannels(channels) => {
            scanner::handle_update_scanner_channels(state, dsp_tx, channels);
        }
        UiToDsp::LockoutScannerChannel(key) => {
            scanner::handle_lockout_scanner_channel(state, dsp_tx, key);
        }
        UiToDsp::UnlockScannerChannel(key) => {
            scanner::handle_unlock_scanner_channel(state, dsp_tx, key);
        }
        UiToDsp::InspectRange(reply) => {
            let _ = reply.try_send(cluster::inspect_range(state));
        }
        UiToDsp::StartRangeSearch(request) => cluster::start_range(state, dsp_tx, *request),
        UiToDsp::RangeSearch(command) => cluster::range_command(state, dsp_tx, command),
        UiToDsp::StartBookmarkCluster {
            source_id,
            priority_interruption,
        } => {
            let reason = cluster::ENABLED;
            cluster::start_bookmarks(state, dsp_tx, source_id, priority_interruption, reason);
        }
        UiToDsp::StartClusterWindow(request) => cluster::start(state, dsp_tx, *request, None),
        UiToDsp::StartClusterScan {
            request,
            center_range_hz,
        } => cluster::start(state, dsp_tx, *request, Some(center_range_hz)),
        commands_outside!(scan) => misrouted("scan"),
    }
}

fn route_decoder(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp) {
    match cmd {
        UiToDsp::SetAcarsEnabled(enable) => set_acars_enabled(state, dsp_tx, enable),
        UiToDsp::SetAcarsRegion(region) => acars::handle_set_acars_region(state, region),
        // --- ACARS output commands (#578) ---
        UiToDsp::SetAcarsJsonlEnabled(enabled) => {
            handle_set_acars_jsonl_enabled(state, dsp_tx, enabled);
        }
        UiToDsp::SetAcarsJsonlPath(path) => handle_set_acars_jsonl_path(state, dsp_tx, &path),
        UiToDsp::SetAcarsNetworkEnabled(enabled) => {
            handle_set_acars_network_enabled(state, dsp_tx, enabled);
        }
        UiToDsp::SetAcarsNetworkAddr(addr) => handle_set_acars_network_addr(state, dsp_tx, &addr),
        UiToDsp::SetAcarsStationId(id) => handle_set_acars_station_id(state, &id),
        UiToDsp::SetOrbcommEnabled(enable) => handle_set_orbcomm_enabled(state, dsp_tx, enable),
        commands_outside!(decoder) => misrouted("decoder"),
    }
}

/// Handle `UiToDsp::SetAcarsEnabled`.
fn set_acars_enabled(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, enable: bool) {
    // Honor TeardownNeeded — handler signaled an
    // unrecoverable double-failure, so tear down the
    // source per the AcarsHandlerOutcome contract.
    // CR round 18 on PR #584.
    if matches!(
        handle_set_acars_enabled(state, enable, dsp_tx),
        AcarsHandlerOutcome::TeardownNeeded
    ) && state.running
    {
        tracing::error!("ACARS SetAcarsEnabled double-failure; tearing down source");
        stop_source(state, dsp_tx, source::Ended::AcarsFailed);
    }
}
