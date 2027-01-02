//! Source lifecycle — open/close, RTL-TCP rebuild/reconnect, persisted
//! tuner settings replay, and frontend/VFO rebuild helpers.

use super::{
    AcarsHandlerOutcome, AudioSinkType, DEVICE_INDEX, DIRECT_SAMPLING_MAX, DIRECT_SAMPLING_MIN,
    DspState, DspToUi, IqFrontend, NetworkSinkStatus, RTL_TCP_STATE_POLL_INTERVAL, RtlSdrSource,
    RtlTcpConnectionState, RxVfo, Source, SourceType, WefaxHandoff, acars_lock_rate_hz,
    acars_lock_rejects_geometry_change, apply_acars_geometry, bias, cleanup, cluster, gain,
    handle_set_acars_enabled, handle_set_orbcomm_enabled, iq_recording_rejects_rate_change, mpsc,
    orbcomm_lock_rejects_geometry_change, radio, reset_wefax_decoder, restore_pre_lock_geometry,
    scanner, stop_source, stop_transcription,
};
use crate::messages::{AirspyUnit, SatelliteTuneError};

pub(super) mod log;
mod open;
mod rate;
mod rtl_tcp;
mod settings;
mod signal_path;
mod start;
mod state;
mod switch;
mod tune;

pub(super) use log::Ended;
pub(super) use open::open_source;
use rate::apply_rate_to_frontend;
pub(super) use rate::{handle_restore_sample_rates, handle_set_decimation, handle_set_sample_rate};
pub(super) use rtl_tcp::{
    handle_disconnect_rtl_tcp, handle_retry_rtl_tcp_now, handle_retry_rtl_tcp_with_takeover,
    handle_set_rtl_tcp_client_config, poll_rtl_tcp_connection_state,
};
pub(super) use settings::{
    handle_refresh_airspy_devices, handle_set_airspy_unit, handle_set_direct_sampling,
    handle_set_file_looping, handle_set_file_path, handle_set_gain, handle_set_gain_by_index,
    handle_set_network_config, handle_set_offset_tuning, handle_set_ppm_correction,
    handle_set_rtl_agc, send,
};
pub(super) use signal_path::{
    LockDecimation, PriorDecimation, auto_decimation_ratio, handle_set_dc_blocking,
    handle_set_fft_enabled, handle_set_fft_rate, handle_set_fft_size, handle_set_iq_correction,
    handle_set_iq_inversion, handle_set_window_function, on_tune_change, rebuild_frontend,
    rebuild_vfo_echoing, report_rate_and_span, vfo_reachable_offset_hz,
};
pub(super) use start::{handle_start, handle_stop};
use start::{send_start_epilogue, start_audio_sink};
pub(super) use state::{Airspy, Channel, Conditioning, Fft, File, Network, Rates, Rtl, RtlTcp};
pub(super) use switch::handle_set_source_type;
use tune::reset_if_retuned;
pub(super) use tune::{
    DIRECT_SAMPLING, airspy_stream_lost, change_failed, commit_center_tune,
    handle_satellite_restore, handle_satellite_tune, handle_set_converter_offset,
    handle_set_vfo_offset, handle_tune, handle_wefax_tune, reason, refusal, sentence,
};

// Only the controller's tests call these from outside this module.
#[cfg(test)]
pub(super) use open::{
    airspy_pre_start_settings, rtl_sdr_pre_start_settings, start_configured_source,
};
#[cfg(test)]
pub(super) use signal_path::rebuild_vfo;
#[cfg(test)]
pub(super) use start::send_started_device_info;
