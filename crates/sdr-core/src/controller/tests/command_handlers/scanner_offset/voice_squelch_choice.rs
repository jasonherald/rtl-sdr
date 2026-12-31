//! The voice squelch that the user selects is the setting of the device. A
//! scanned channel with a voice squelch of its own overrides it only while
//! the scanner is on that channel.
use super::*;
use sdr_dsp::voice_squelch::VoiceSquelchMode::{Off, Snr, Syllabic};

const CHOICES: [VoiceSquelchMode; 2] = [Syllabic { threshold: 0.15 }, Snr { threshold_db: 6.0 }];
const DWELL_MS: u32 = 100;
/// More than the ticks of 10 ms in the settling and dwell of one channel.
const MAX_TICKS: usize = 100;
const FIRST_HZ: u64 = 146_520_000;
const CHANNEL_STEP_HZ: u64 = 25_000;

/// A sequential scan over NFM channels with these voice squelches.
struct Scan {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    rx: mpsc::Receiver<DspToUi>,
}

impl Scan {
    fn new(overrides: &[Option<VoiceSquelchMode>]) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source_type = SourceType::Airspy;
        state.source = Some(Box::new(RecordingSource::default()));
        state.running = true;
        let [_, nfm] = lrpt_scanner_channels(DWELL_MS);
        let channels = (FIRST_HZ..)
            .step_by(usize::try_from(CHANNEL_STEP_HZ).unwrap())
            .zip(overrides)
            .map(|(frequency_hz, voice_squelch)| {
                let mut channel = nfm.clone();
                channel.key.frequency_hz = frequency_hz;
                channel.voice_squelch = *voice_squelch;
                channel
            })
            .collect();
        let mut scan = Self { state, tx, rx };
        scan.command(UiToDsp::SetAutoSquelch(true));
        scan.command(UiToDsp::UpdateScannerChannels(channels));
        scan.command(UiToDsp::SetScannerEnabled(true));
        assert_eq!(scan.hops(), [FIRST_HZ]);
        scan
    }

    fn command(&mut self, cmd: UiToDsp) {
        handle_command(&mut self.state, &self.tx, cmd);
    }

    fn hops(&self) -> Vec<u64> {
        self.rx
            .try_iter()
            .filter_map(|event| match event {
                DspToUi::ScannerActiveChannelChanged { key: Some(key), .. } => {
                    Some(key.frequency_hz)
                }
                _ => None,
            })
            .collect()
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn tick(&mut self) {
        let ten_ms = self.state.sample_rate as usize / 100;
        scanner::sample_tick(&mut self.state, &self.tx, ten_ms);
    }

    /// Let the dwell run out, up to the hop to the channel at `index`.
    fn hop_to(&mut self, index: u64) {
        let hops = (0..MAX_TICKS).find_map(|_| {
            self.tick();
            Some(self.hops()).filter(|hops| !hops.is_empty())
        });
        assert_eq!(hops, Some(vec![FIRST_HZ + index * CHANNEL_STEP_HZ]));
    }

    /// Let the dwell run out, up to the hop to the channel at `index`, and
    /// return the voice squelch that the hop reports as the channel's own.
    fn reported_on_hop_to(&mut self, index: u64) -> Option<VoiceSquelchMode> {
        let hop = (0..MAX_TICKS).find_map(|_| {
            self.tick();
            self.rx.try_iter().find_map(|event| match event {
                DspToUi::ScannerActiveChannelChanged {
                    key: Some(key),
                    voice_squelch,
                    ..
                } => Some((key.frequency_hz, voice_squelch)),
                _ => None,
            })
        });
        let (frequency_hz, reported) = hop.expect("a hop within the tick limit");
        assert_eq!(frequency_hz, FIRST_HZ + index * CHANNEL_STEP_HZ);
        reported
    }

    /// The setting, which must be the one that gates the audio too.
    fn voice(&self) -> VoiceSquelchMode {
        let gate = self.state.radio.af_chain().voice_squelch_mode();
        assert_eq!(self.state.radio.voice_squelch_mode(), gate);
        gate
    }
}

#[test]
fn a_selected_voice_squelch_stays_through_a_scan_without_overrides() {
    for choice in CHOICES {
        let mut scan = Scan::new(&[None, None]);
        scan.command(UiToDsp::SetVoiceSquelchMode(choice));
        for index in [1, 0, 1, 0] {
            scan.hop_to(index);
            assert_eq!(scan.voice(), choice);
        }
        scan.command(UiToDsp::SetScannerEnabled(false));
        assert_eq!(scan.voice(), choice);
    }
}

#[test]
fn a_selected_syllabic_squelch_is_back_after_a_channel_that_overrides_it() {
    returns_after_an_override(CHOICES[0]);
}

#[test]
fn a_selected_snr_squelch_is_back_after_a_channel_that_overrides_it() {
    returns_after_an_override(CHOICES[1]);
}

fn returns_after_an_override(choice: VoiceSquelchMode) {
    let mut scan = Scan::new(&[None, Some(Off), None]);
    scan.command(UiToDsp::SetVoiceSquelchMode(choice));
    assert_eq!(scan.voice(), choice);
    scan.hop_to(1);
    assert_eq!(scan.voice(), Off, "the channel's own setting is in force");
    scan.hop_to(2);
    assert_eq!(scan.voice(), choice, "the scanner left the override");
}

#[test]
fn a_voice_squelch_of_a_channel_does_not_gate_the_channels_after_it() {
    let mut scan = Scan::new(&[None, Some(CHOICES[1]), None]);
    assert_eq!(scan.voice(), Off);
    scan.hop_to(1);
    assert_eq!(scan.voice(), CHOICES[1]);
    scan.hop_to(2);
    assert_eq!(scan.voice(), Off, "the user never selected one");
}

/// A scan that has reached a channel with `channel`, after the user selected
/// `choice`. The channel after it has none.
fn on_an_override(choice: VoiceSquelchMode, channel: VoiceSquelchMode) -> Scan {
    let mut scan = Scan::new(&[None, Some(channel), None]);
    scan.command(UiToDsp::SetVoiceSquelchMode(choice));
    scan.hop_to(1);
    assert_eq!(scan.voice(), channel);
    scan
}

fn key(index: u64) -> sdr_scanner::ChannelKey {
    let [_, nfm] = lrpt_scanner_channels(DWELL_MS);
    sdr_scanner::ChannelKey {
        frequency_hz: FIRST_HZ + index * CHANNEL_STEP_HZ,
        ..nfm.key
    }
}

/// `end` stops the scan on the overriding channel.
fn returns_at_the_end(end: impl Fn(&mut Scan)) {
    for choice in CHOICES {
        let mut scan = on_an_override(choice, Off);
        end(&mut scan);
        assert_eq!(scan.voice(), choice);
    }
}

#[test]
fn a_selected_voice_squelch_is_back_after_a_scan_that_stops_on_an_override() {
    returns_at_the_end(|scan| {
        scan.command(UiToDsp::SetScannerEnabled(false));
        let reported = scan.rx.try_iter().find_map(|event| match event {
            DspToUi::ScannerStopped(tune) => Some(tune.voice_squelch),
            _ => None,
        });
        assert_eq!(reported, Some(scan.voice()), "the stop report");
    });
}

#[test]
fn a_selected_voice_squelch_is_back_when_the_last_channel_is_locked_out() {
    returns_at_the_end(|scan| {
        for index in [0, 2, 1] {
            scan.command(UiToDsp::LockoutScannerChannel(key(index)));
        }
        assert!(scan.state.scan.scanner.is_enabled());
        assert_eq!(scan.hops(), [] as [u64; 0]);
    });
}

#[test]
fn a_selected_voice_squelch_is_back_when_the_channel_list_is_emptied() {
    returns_at_the_end(|scan| scan.command(UiToDsp::UpdateScannerChannels(Vec::new())));
}

#[test]
fn a_selected_voice_squelch_is_back_when_a_recording_ends_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    returns_at_the_end(|scan| {
        scan.command(UiToDsp::StartAudioRecording(dir.path().join("scan.wav")));
        assert!(!scan.state.scan.scanner.is_enabled());
    });
}

#[test]
fn a_selected_voice_squelch_is_back_when_a_hop_loses_the_tune() {
    returns_at_the_end(|scan| {
        scan.state.source_type = SourceType::RtlSdr;
        scan.state.source = Some(Box::new(RecordingSource {
            fail_restore: true,
            ..Default::default()
        }));
        for _ in 0..MAX_TICKS {
            scan.tick();
        }
        assert!(!scan.state.scan.scanner.is_enabled());
        assert!(!scan.state.running);
    });
}

/// The scanner stays switched on and on its channel while `commands` take the
/// receiver down and up, so the channel's setting stays in force as well.
fn stays_on_the_channel(commands: impl Fn(&mut Scan)) {
    for (choice, channel) in [(Off, CHOICES[1]), (CHOICES[0], Off)] {
        let mut scan = on_an_override(choice, channel);
        scan.state.source_factory = Some(|_| Box::new(RecordingSource::default()));
        let phase = scan.state.scan.scanner.state();
        commands(&mut scan);
        assert!(scan.state.running);
        assert_eq!(scan.state.scan.scanner.state(), phase);
        assert!(scan.hops() == [0; 0], "no new visit");
        assert_eq!(scan.voice(), channel);
        scan.hop_to(2);
        assert_eq!(scan.voice(), choice);
    }
}

#[test]
fn a_channels_voice_squelch_stays_in_force_across_stop_and_play() {
    stays_on_the_channel(|scan| {
        scan.command(UiToDsp::Stop);
        assert!(!scan.state.running);
        scan.command(UiToDsp::Start);
    });
}

#[test]
fn a_channels_voice_squelch_stays_in_force_across_a_live_source_switch() {
    stays_on_the_channel(|scan| {
        scan.command(UiToDsp::SetSourceType {
            id: crate::messages::SourceSelectionId(1),
            source_type: SourceType::RtlSdr,
        });
        assert_eq!(scan.state.source_type, SourceType::RtlSdr);
    });
}

/// The receiver still has the tune of the channel before.
#[test]
fn a_rejected_hop_keeps_the_voice_squelch_of_the_channel_before() {
    let mut scan = Scan::new(&[None, Some(CHOICES[1]), Some(Off), None]);
    scan.command(UiToDsp::SetVoiceSquelchMode(CHOICES[0]));
    scan.hop_to(1);
    scan.state.source = Some(Box::new(RecordingSource {
        reject_tune: true,
        ..Default::default()
    }));
    // The channel with `Off`, then the one without a setting of its own.
    let expected = [2, 3].map(|index| key(index).frequency_hz);
    let mut rejected = Vec::new();
    for _ in 0..MAX_TICKS {
        scan.tick();
        for event in scan.rx.try_iter() {
            if let DspToUi::ScannerRetuneFailed(key) = event {
                rejected.push(key.frequency_hz);
            }
        }
        assert_eq!(scan.voice(), CHOICES[1]);
        if rejected.len() >= expected.len() {
            break;
        }
    }
    assert_eq!(
        rejected, expected,
        "two rejected hops within {MAX_TICKS} ticks"
    );
}

/// A bookmark edited by hand can hold a threshold that the detector refuses.
/// The user's setting stays in force then, and the hop has to say so: the
/// UI shows what the hop reports.
#[test]
fn a_hop_reports_no_voice_squelch_of_the_channels_own_if_the_detector_refused_it() {
    const REFUSED: VoiceSquelchMode = Syllabic { threshold: -1.0 };
    let mut scan = Scan::new(&[None, Some(REFUSED), Some(CHOICES[1])]);
    scan.command(UiToDsp::SetVoiceSquelchMode(CHOICES[0]));
    for (index, own) in [(1, None), (2, Some(CHOICES[1]))] {
        assert_eq!(scan.reported_on_hop_to(index), own, "channel {index}");
        assert_eq!(scan.voice(), own.unwrap_or(CHOICES[0]), "channel {index}");
    }
}

#[test]
fn a_satellite_pass_that_takes_the_receiver_ends_the_override() {
    returns_at_the_end(|scan| {
        scan.command(UiToDsp::TrySatelliteTune(137_900_000.0));
        assert!(!scan.state.scan.scanner.is_enabled());
        assert!(scan.state.running);
    });
}

/// The catcher never takes the receiver from a scan.
#[test]
fn a_refused_wefax_tune_leaves_the_scan_and_the_override_alone() {
    let mut scan = on_an_override(CHOICES[0], Off);
    scan.command(UiToDsp::TryWefaxTune {
        id: 1,
        freq_hz: 8_682_000,
    });
    assert!(scan.state.scan.scanner.is_enabled());
    assert_eq!(scan.voice(), Off);
    scan.hop_to(2);
    assert_eq!(scan.voice(), CHOICES[0]);
}

#[test]
fn a_selected_voice_squelch_is_back_when_the_overriding_channel_is_locked_out() {
    returns_at_the_end(|scan| {
        scan.command(UiToDsp::LockoutScannerChannel(key(1)));
        assert_eq!(scan.hops(), [key(2).frequency_hz]);
    });
}

/// The edit counts at once and after the visit. The next visit to the channel
/// goes by the channel's setting again.
fn edit_on_an_override(
    choice: VoiceSquelchMode,
    channel: VoiceSquelchMode,
    edit: UiToDsp,
    expected: VoiceSquelchMode,
) {
    let mut scan = on_an_override(choice, channel);
    scan.command(edit);
    assert_eq!(scan.voice(), expected, "in force at once");
    for index in [2, 0] {
        scan.hop_to(index);
        assert_eq!(scan.voice(), expected, "the user's setting from now on");
    }
    scan.hop_to(1);
    assert_eq!(scan.voice(), channel, "a later visit");
    scan.hop_to(2);
    assert_eq!(scan.voice(), expected);
}

#[test]
fn a_mode_selected_on_an_overriding_channel_is_the_users_setting() {
    let [syllabic, snr] = CHOICES;
    for (choice, channel, edit) in [
        (Off, snr, syllabic),
        (syllabic, Off, snr),
        (snr, syllabic, Off),
    ] {
        edit_on_an_override(choice, channel, UiToDsp::SetVoiceSquelchMode(edit), edit);
    }
}

#[test]
fn a_threshold_edited_on_an_overriding_channel_is_in_the_units_of_that_channel() {
    let [syllabic, snr] = CHOICES;
    let edited = Snr { threshold_db: 9.0 };
    for choice in [Off, syllabic, Snr { threshold_db: 3.0 }] {
        edit_on_an_override(choice, snr, UiToDsp::SetVoiceSquelchThreshold(9.0), edited);
    }
}

/// The edit was sent before the hop to a channel that has no threshold.
#[test]
fn a_threshold_edit_that_meets_an_override_without_one_does_not_switch_the_squelch_off() {
    edit_on_an_override(
        CHOICES[0],
        Off,
        UiToDsp::SetVoiceSquelchThreshold(0.25),
        Syllabic { threshold: 0.25 },
    );
}

/// Play a steady tone in the voice band until the SNR gate opens, and let
/// the engine report it.
fn open_the_gate(scan: &mut Scan) {
    /// About 1 kHz at the 50 kHz of NFM audio.
    const CYCLE_SAMPLES: u16 = 48;
    /// About a second of the tone, well past the time the gate takes to open.
    const CYCLES: usize = 1_000;
    let tone: Vec<_> = (0..CYCLE_SAMPLES)
        .map(|n| std::f32::consts::TAU * f32::from(n) / f32::from(CYCLE_SAMPLES))
        .map(|phase| sdr_types::Stereo::mono(phase.sin()))
        .collect::<Vec<_>>()
        .repeat(CYCLES);
    let radio = &mut scan.state.radio;
    let mut output = vec![sdr_types::Stereo::default(); radio.max_output_samples(tone.len())];
    radio.af_chain_mut().process(&tone, &mut output).unwrap();
    assert!(radio.voice_squelch_open());
    crate::controller::radio::publish_squelch_status(&mut scan.state, &scan.tx);
}

/// The UI redraws the voice squelch when the scan ends and shows its gate
/// as closed. A gate that stays open through the end sends no edge, so the
/// engine has to say again that it is open.
#[test]
fn a_voice_gate_that_stays_open_through_the_end_of_a_scan_is_reported_again() {
    const USERS: VoiceSquelchMode = Snr { threshold_db: 6.0 };
    const CHANNELS: VoiceSquelchMode = Snr { threshold_db: 9.0 };
    let dir = tempfile::tempdir().unwrap();
    let mut scan = on_an_override(USERS, CHANNELS);
    open_the_gate(&mut scan);
    let _reported_before = scan.rx.try_iter().count();

    scan.command(UiToDsp::StartAudioRecording(dir.path().join("scan.wav")));
    assert!(!scan.state.scan.scanner.is_enabled());
    assert_eq!(scan.voice(), USERS);
    assert!(scan.state.radio.voice_squelch_open(), "the call goes on");

    let idle = |event: &DspToUi| {
        matches!(
            event,
            DspToUi::ScannerActiveChannelChanged { key: None, .. }
        )
    };
    let after_the_end: Vec<_> = scan
        .rx
        .try_iter()
        .skip_while(|event| !idle(event))
        .collect();
    assert!(!after_the_end.is_empty(), "the scan reports its end");
    let reported_open = after_the_end
        .iter()
        .any(|event| matches!(event, DspToUi::VoiceSquelchOpenChanged(true)));
    assert!(reported_open, "the gate is open and the UI has to hear it");
}
