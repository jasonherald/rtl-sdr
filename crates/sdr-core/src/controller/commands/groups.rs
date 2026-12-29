//! The routing table: which group each [`UiToDsp`](crate::messages::UiToDsp)
//! variant belongs to.
//!
//! Each macro expands to an or-pattern of its variants. The patterns bind
//! nothing, so the dispatcher can match on a group and still pass the
//! command on by value.

/// Play, stop, and where the receiver is tuned.
macro_rules! source_commands {
    () => {
        UiToDsp::Start
            | UiToDsp::Stop
            | UiToDsp::Shutdown(_)
            | UiToDsp::Tune { .. }
            | UiToDsp::TryWefaxTune { .. }
            | UiToDsp::TrySatelliteTune(_)
            | UiToDsp::RestoreSatelliteTune(_)
            | UiToDsp::RestoreSampleRates { .. }
            | UiToDsp::SetSampleRate { .. }
            | UiToDsp::SetDecimation(_)
            | UiToDsp::SetVfoOffset(_)
            | UiToDsp::SetConverterOffset(_)
    };
}

/// Which receiver is selected and how to reach it.
macro_rules! device_commands {
    () => {
        UiToDsp::SetSourceType { .. }
            | UiToDsp::SetNetworkConfig { .. }
            | UiToDsp::SetRtlTcpClientConfig { .. }
            | UiToDsp::SetFilePath(_)
            | UiToDsp::SetFileLooping(_)
            | UiToDsp::SetAirspyUnit(_)
            | UiToDsp::RefreshAirspyDevices
            | UiToDsp::DisconnectRtlTcp
            | UiToDsp::RetryRtlTcpNow
            | UiToDsp::RetryRtlTcpWithTakeover
    };
}

/// Tuner settings: gain, AGC, correction, sampling mode and antenna power.
macro_rules! tuner_commands {
    () => {
        UiToDsp::SetDirectSampling(_)
            | UiToDsp::SetOffsetTuning(_)
            | UiToDsp::SetRtlAgc(_)
            | UiToDsp::SetPpmCorrection(_)
            | UiToDsp::RestoreTunerGains { .. }
            | UiToDsp::SetAirspyGain { .. }
            | UiToDsp::SetGain(_)
            | UiToDsp::SetAgc(_)
            | UiToDsp::SetSoftwareAgc(_)
            | UiToDsp::SetGainByIndex(_)
            | UiToDsp::RestoreBiasPreferences(_)
            | UiToDsp::SetBiasTee { .. }
    };
}

/// Demodulation, squelch, filters and the spectrum display.
macro_rules! signal_commands {
    () => {
        UiToDsp::SetDemodMode(_)
            | UiToDsp::SetBandwidth(_)
            | UiToDsp::SetSquelch(_)
            | UiToDsp::SetSquelchEnabled(_)
            | UiToDsp::SetAutoSquelch(_)
            | UiToDsp::SetDeemphasis(_)
            | UiToDsp::SetNbEnabled(_)
            | UiToDsp::SetNbLevel(_)
            | UiToDsp::SetFmIfNrEnabled(_)
            | UiToDsp::SetWfmStereo(_)
            | UiToDsp::SetHighPass(_)
            | UiToDsp::SetNotchEnabled(_)
            | UiToDsp::SetNotchFrequency(_)
            | UiToDsp::SetCtcssMode(_)
            | UiToDsp::SetCtcssThreshold(_)
            | UiToDsp::SetVoiceSquelchMode(_)
            | UiToDsp::SetVoiceSquelchThreshold(_)
            | UiToDsp::SetDcBlocking(_)
            | UiToDsp::SetIqInversion(_)
            | UiToDsp::SetIqCorrection(_)
            | UiToDsp::SetFftSize(_)
            | UiToDsp::SetWindowFunction(_)
            | UiToDsp::SetFftRate(_)
            | UiToDsp::SetFftEnabled(_)
    };
}

/// Where audio goes: speaker, network, recordings, taps and transcription.
macro_rules! output_commands {
    () => {
        UiToDsp::SetVolume(_)
            | UiToDsp::SetAudioDevice(_)
            | UiToDsp::SetAudioSinkType(_)
            | UiToDsp::SetNetworkSinkConfig { .. }
            | UiToDsp::StartAudioRecording(_)
            | UiToDsp::StartSatelliteAudioRecording(_)
            | UiToDsp::StopAudioRecording
            | UiToDsp::StartIqRecording(_)
            | UiToDsp::StopIqRecording
            | UiToDsp::EnableAudioTap(_)
            | UiToDsp::DisableAudioTap
            | UiToDsp::EnableTranscription(_)
            | UiToDsp::DisableTranscription
    };
}

/// Image decoders: LRPT, SSTV and WEFAX.
macro_rules! imaging_commands {
    () => {
        UiToDsp::SetLrptImage(_)
            | UiToDsp::SetLrptDownlink(_)
            | UiToDsp::BeginLrptPass { .. }
            | UiToDsp::FinalizeLrptPass
            | UiToDsp::ClearLrptImage
            | UiToDsp::SetSstvImage(_)
            | UiToDsp::ClearSstvImage
            | UiToDsp::SetWefaxImage(_)
            | UiToDsp::ClearWefaxImage
            | UiToDsp::ResetWefaxDecoder
            | UiToDsp::ResetImagingDecoders
    };
}

/// Sequential scanning, Cluster scan and Range Search.
macro_rules! scan_commands {
    () => {
        UiToDsp::SetScannerEnabled(_)
            | UiToDsp::UpdateScannerChannels(_)
            | UiToDsp::LockoutScannerChannel(_)
            | UiToDsp::UnlockScannerChannel(_)
            | UiToDsp::InspectRange(_)
            | UiToDsp::StartRangeSearch(_)
            | UiToDsp::RangeSearch(_)
            | UiToDsp::StartBookmarkCluster { .. }
            | UiToDsp::StartClusterWindow(_)
            | UiToDsp::StartClusterScan { .. }
    };
}

/// Wideband data decoders: ACARS and Orbcomm.
macro_rules! decoder_commands {
    () => {
        UiToDsp::SetAcarsEnabled(_)
            | UiToDsp::SetAcarsRegion(_)
            | UiToDsp::SetAcarsJsonlEnabled(_)
            | UiToDsp::SetAcarsJsonlPath(_)
            | UiToDsp::SetAcarsNetworkEnabled(_)
            | UiToDsp::SetAcarsNetworkAddr(_)
            | UiToDsp::SetAcarsStationId(_)
            | UiToDsp::SetOrbcommEnabled(_)
    };
}

/// Every command that belongs to a group other than the one named. A
/// router ends with this arm in place of `_`, so the compiler still
/// reports a variant that none of its arms names.
macro_rules! commands_outside {
    (source) => {
        device_commands!()
            | tuner_commands!()
            | signal_commands!()
            | output_commands!()
            | imaging_commands!()
            | scan_commands!()
            | decoder_commands!()
    };
    (device) => {
        source_commands!()
            | tuner_commands!()
            | signal_commands!()
            | output_commands!()
            | imaging_commands!()
            | scan_commands!()
            | decoder_commands!()
    };
    (tuner) => {
        source_commands!()
            | device_commands!()
            | signal_commands!()
            | output_commands!()
            | imaging_commands!()
            | scan_commands!()
            | decoder_commands!()
    };
    (signal) => {
        source_commands!()
            | device_commands!()
            | tuner_commands!()
            | output_commands!()
            | imaging_commands!()
            | scan_commands!()
            | decoder_commands!()
    };
    (output) => {
        source_commands!()
            | device_commands!()
            | tuner_commands!()
            | signal_commands!()
            | imaging_commands!()
            | scan_commands!()
            | decoder_commands!()
    };
    (imaging) => {
        source_commands!()
            | device_commands!()
            | tuner_commands!()
            | signal_commands!()
            | output_commands!()
            | scan_commands!()
            | decoder_commands!()
    };
    (scan) => {
        source_commands!()
            | device_commands!()
            | tuner_commands!()
            | signal_commands!()
            | output_commands!()
            | imaging_commands!()
            | decoder_commands!()
    };
    (decoder) => {
        source_commands!()
            | device_commands!()
            | tuner_commands!()
            | signal_commands!()
            | output_commands!()
            | imaging_commands!()
            | scan_commands!()
    };
}
