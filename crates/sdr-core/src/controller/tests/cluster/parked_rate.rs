//! A cluster scan takes the receiver's whole rate. Every way out of it gives
//! the manual channel its own decimation back, once.
use super::*;
use crate::controller::tests::rates_reported;

/// The manual channel's. The demodulator would take 4.
const PARKED: u32 = 2;
const STEP: i32 = 1_000_000;
const QUIET_READS: usize = 14;
const PASS: f64 = 137_900_000.0;
/// How far the first read after a filter reset can be from its 10 ms. A
/// filter for another decimation gives twice or half as much.
const LATE_FRAMES: usize = 64;

fn rate(ratio: u32) -> f64 {
    f64::from(RATE / ratio)
}

/// Two channels in each of two windows, the first at the manual center.
fn list() -> Vec<ScannerChannel> {
    let pair = |n| [bookmark(n * STEP - OFFSET), bookmark(n * STEP + OFFSET)];
    [0, 1].into_iter().flat_map(pair).collect()
}

fn parked(mut rig: Rig) -> Rig {
    rig.command(UiToDsp::SetDecimation(PARKED));
    rig.ui.try_iter().for_each(drop);
    rig
}

/// Takes a tune from the Sequential scanner and from the user as well.
fn tunable(tunes: &mpsc::Sender<f64>) -> Rig {
    let deferred = Some(tunes.clone());
    Rig::live(|receiver| {
        Box::new(LocalReceiver {
            deferred,
            ..receiver
        })
    })
}

fn assert_scanning(rig: &Rig) {
    assert!(rig.state.scan.cluster.is_some());
    assert_eq!(rig.state.frontend.decim_ratio(), 1);
}

fn assert_given_back(rig: &mut Rig, way: &str) {
    assert!(rig.state.scan.cluster.is_none(), "{way}");
    assert_eq!(rig.state.frontend.decim_ratio(), PARKED, "{way}");
    let events: Vec<_> = rig.ui.try_iter().collect();
    assert_eq!(
        rates_reported(&events),
        [rate(1), rate(PARKED)],
        "{way}: the rate goes up once and comes back once"
    );
    // The spectrum covers the raw rate, which a scan leaves alone.
    let span = |event: &DspToUi| matches!(event, DspToUi::DisplayBandwidth(_));
    assert!(!events.iter().any(span), "{way}");
    assert_vfo_fits(rig, way);
}

/// The channel filter and the front end agree on the rate between them.
fn assert_vfo_fits(rig: &mut Rig, way: &str) {
    if !rig.state.running {
        return;
    }
    let heard = manual_read(rig);
    let expected = AUDIO_READ_FRAMES - LATE_FRAMES..=AUDIO_READ_FRAMES + LATE_FRAMES;
    assert!(expected.contains(&heard), "{way}: {heard}");
}

/// The frames of one read for the speaker.
fn manual_read(rig: &mut Rig) -> usize {
    rig.state.diag.audio_frames_written = 0;
    rig.read(Input::Upper);
    usize::try_from(rig.state.diag.audio_frames_written).unwrap()
}

type End = fn(&mut Rig);

fn to_the_second_window(rig: &mut Rig) {
    for _ in 0..QUIET_READS {
        rig.read(Input::Quiet);
    }
    assert!(rig.state.center_freq > f64::from(CENTER));
    assert_scanning(rig);
}

fn refuse_the_next_tune(rig: &Rig) {
    let refused = SourceError::TuneFailed("PLL unlocked".into());
    rig.reject.send(refused).unwrap();
}

fn hop_into(rig: &mut Rig, error: SourceError) {
    rig.reject.send(error).unwrap();
    for _ in 0..QUIET_READS {
        rig.read(Input::Quiet);
    }
}

const COMMANDS: [(&str, End); 7] = [
    ("switched off", |rig| {
        rig.command(UiToDsp::SetScannerEnabled(false));
    }),
    ("another command", |rig| {
        rig.command(UiToDsp::SetBandwidth(BANDWIDTH));
    }),
    ("satellite pass", |rig| {
        rig.command(UiToDsp::TrySatelliteTune(PASS));
    }),
    ("satellite pass that fails", |rig| {
        refuse_the_next_tune(rig);
        rig.command(UiToDsp::TrySatelliteTune(PASS));
    }),
    ("source stopped", |rig| rig.command(UiToDsp::Stop)),
    ("edit with nothing left to scan", |rig| {
        rig.command(UiToDsp::UpdateScannerChannels(Vec::new()));
    }),
    ("restart that fails", |rig| {
        // At the manual center, so the first tune is that of the restart.
        refuse_the_next_tune(rig);
        rig.command(UiToDsp::SetSquelch(GATE_DB - 1.0));
    }),
];

const STREAM: [(&str, End); 7] = [
    ("read error", |rig| rig.read(Input::Disconnected)),
    ("end of the stream", |rig| rig.read(Input::End)),
    ("gap", |rig| rig.read(Input::Gap)),
    ("front end failure", |rig| {
        let spectrum = std::mem::take(&mut rig.state.bufs.fft);
        rig.read(Input::Quiet);
        rig.state.bufs.fft = spectrum;
    }),
    ("hop that is refused", |rig| {
        hop_into(rig, SourceError::TuneFailed("PLL unlocked".into()));
    }),
    ("hop that loses the receiver", |rig| {
        hop_into(rig, SourceError::ReadFailed("reader lost".into()));
    }),
    ("return that is refused", |rig| {
        to_the_second_window(rig);
        refuse_the_next_tune(rig);
        rig.command(UiToDsp::SetScannerEnabled(false));
        assert!(!rig.state.running);
    }),
];

#[test]
fn the_decimation_is_put_back_when_a_cluster_scan_ends() {
    for (way, end) in COMMANDS.into_iter().chain(STREAM) {
        let mut rig = parked(Rig::new(None));
        rig.bookmarks(list());
        assert_scanning(&rig);
        end(&mut rig);
        assert_given_back(&mut rig, way);
    }
}

/// A return that fails stops the source, and a stop must find the front end
/// as the manual channel had it.
#[test]
fn the_decimation_is_back_before_the_receiver_returns() {
    let mut rig = parked(Rig::new(None));
    rig.bookmarks(list());
    to_the_second_window(&mut rig);
    refuse_the_next_tune(&rig);
    rig.command(UiToDsp::SetScannerEnabled(false));
    let events: Vec<_> = rig.ui.try_iter().collect();
    let back = |event: &DspToUi| matches!(event, DspToUi::SampleRateChanged(hz) if *hz < rate(1));
    let stopped = |event: &DspToUi| matches!(event, DspToUi::SourceStopped(_));
    let back = events.iter().position(back).unwrap();
    assert!(back < events.iter().position(stopped).unwrap());
}

/// An RTL-SDR has no tune that leaves the stream alone.
#[test]
fn an_rtl_sdr_gets_its_decimation_back_too() {
    for (way, end) in &COMMANDS[..3] {
        let mut rig = parked(rtl::rig(None, false));
        rig.bookmarks(list());
        to_the_second_window(&mut rig);
        end(&mut rig);
        assert_given_back(&mut rig, way);
    }
}

#[test]
fn a_recording_gets_the_decimation_of_before_the_scan_in_both_windows() {
    let dir = tempfile::tempdir().unwrap();
    for (away, iq) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut rig = parked(Rig::new(None));
        rig.bookmarks(list());
        if away {
            to_the_second_window(&mut rig);
        }
        let path = dir.path().join(format!("{away}-{iq}.wav"));
        rig.command(if iq {
            UiToDsp::StartIqRecording(path)
        } else {
            UiToDsp::StartAudioRecording(path)
        });
        assert!(crate::controller::audio::recording_active(&rig.state));
        assert_given_back(&mut rig, "recording");
    }
}

#[test]
fn a_manual_tune_and_the_sequential_scanner_get_the_decimation_back() {
    let (tunes, _taken) = mpsc::channel();
    let ends: [(&str, End); 2] = [
        ("tune", |rig| rig.command(tune_request(145e6))),
        ("sequential", |rig| {
            rig.command(UiToDsp::SetScannerEnabled(true));
            assert!(rig.state.scan.scanner.is_enabled());
        }),
    ];
    for (way, end) in ends {
        let mut rig = parked(tunable(&tunes));
        rig.bookmarks(list());
        assert_scanning(&rig);
        end(&mut rig);
        assert_given_back(&mut rig, way);
    }
}

/// A channel of another mode makes the scanner take the list one by one.
#[test]
fn an_edit_that_cannot_be_a_cluster_scans_at_the_old_decimation() {
    let (tunes, _taken) = mpsc::channel();
    let mut rig = parked(tunable(&tunes));
    rig.bookmarks(list());
    let mut mixed = list();
    mixed[1].demod_mode = DemodMode::Am;
    rig.command(UiToDsp::UpdateScannerChannels(mixed));
    assert!(rig.state.scan.scanner.is_enabled());
    assert_given_back(&mut rig, "plan rejected");
}

#[test]
fn a_scan_whose_first_tune_fails_changes_no_rate() {
    let refused = SourceError::TuneFailed("PLL unlocked".into());
    let mut rig = Rig::new(None);
    rig.command(UiToDsp::SetDecimation(PARKED));
    rig.ui.try_iter().for_each(drop);
    rig.reject.send(refused).unwrap();
    rig.bookmarks(list());
    assert!(rig.state.scan.cluster.is_none());
    assert_eq!(rig.state.frontend.decim_ratio(), PARKED);
    let events: Vec<_> = rig.ui.try_iter().collect();
    assert_eq!(rates_reported(&events), [] as [f64; 0]);
    assert_vfo_fits(&mut rig, "first tune");
}

/// The engine's client goes before the first message, or during the scan.
#[test]
fn a_client_that_is_gone_leaves_no_wide_path_behind() {
    let mut rig = parked(Rig::new(None));
    let _gone = rig.request(|request| request.events = mpsc::channel().0);
    assert_given_back(&mut rig, "gone at the start");

    let mut rig = parked(Rig::new(None));
    drop(rig.request(|_| {}));
    assert_scanning(&rig);
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Upper);
        if rig.state.scan.cluster.is_none() {
            break;
        }
    }
    assert_given_back(&mut rig, "gone during the scan");
}

/// The scan that follows an edit does not take the wide rate of the one
/// before for the manual channel's.
#[test]
fn an_edit_restarts_the_scan_and_still_keeps_the_manual_decimation() {
    let mut rig = parked(Rig::new(None));
    rig.bookmarks(list());
    for step in 1..=3_i16 {
        rig.command(UiToDsp::SetSquelch(GATE_DB - f32::from(step)));
        assert_scanning(&rig);
    }
    rig.ui.try_iter().for_each(drop);
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert_eq!(rig.state.frontend.decim_ratio(), PARKED);
}

/// The user's own choice in the middle of a scan is for the manual channel.
#[test]
fn a_decimation_that_is_chosen_during_a_scan_applies_after_it() {
    let mut rig = parked(Rig::new(None));
    rig.bookmarks(list());
    rig.command(UiToDsp::SetDecimation(4));
    assert_scanning(&rig);
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert_eq!(rig.state.frontend.decim_ratio(), 4);
    assert_vfo_fits(&mut rig, "chosen during the scan");
}

/// A ratio is a choice for one rate. At another one the demodulator's own
/// is taken, and the channel filter is built for it.
#[test]
fn another_sample_rate_gets_the_decimation_that_fits_it() {
    const FASTER: f64 = 2.0 * RATE as f64;
    let mut rig = parked(Rig::new(None));
    rig.bookmarks(list());
    rig.state.sample_rate = FASTER;
    crate::controller::rebuild_frontend(&mut rig.state).unwrap();
    rig.command(UiToDsp::SetScannerEnabled(false));
    let if_rate = rig.state.radio.demod_config().if_sample_rate;
    let fitting = auto_decimation_ratio(FASTER, if_rate);
    assert_ne!(fitting, PARKED);
    assert_eq!(rig.state.frontend.decim_ratio(), fitting);
    // A read is half as long now.
    let heard = manual_read(&mut rig);
    assert!(
        heard.abs_diff(AUDIO_READ_FRAMES / 2) <= LATE_FRAMES,
        "{heard}"
    );
}

/// No filter exists for the ratio that such a rate would need.
const ABSURD_RATE: f64 = 1e12;

fn decimation_errors(rig: &Rig) -> usize {
    let failed =
        |event: &DspToUi| matches!(event, DspToUi::Error(text) if text.contains("Decimation"));
    rig.ui.try_iter().filter(failed).count()
}

/// The front end stays at the full rate then, and the manual channel must
/// work with that.
#[test]
fn a_decimation_that_cannot_be_put_back_is_reported_and_the_filter_fits_what_stayed() {
    let mut rig = parked(Rig::new(None));
    rig.bookmarks(list());
    rig.state.sample_rate = ABSURD_RATE;
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert!(rig.state.running);
    assert_eq!(rig.state.frontend.decim_ratio(), 1);
    assert_eq!(decimation_errors(&rig), 1);
    rig.state.sample_rate = f64::from(RATE);
    assert_vfo_fits(&mut rig, "decimation refused");
}

#[test]
fn a_filter_that_cannot_be_rebuilt_either_is_reported_too() {
    let mut rig = parked(Rig::new(None));
    rig.bookmarks(list());
    rig.state.sample_rate = ABSURD_RATE;
    rig.state.channel.bandwidth = 0.0;
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert_eq!(decimation_errors(&rig), 2);
}

/// A preview that the panel asks for meanwhile is still good afterwards.
#[test]
fn range_search_sees_and_uses_the_manual_decimation() {
    let inspect = |rig: &Rig| crate::controller::cluster::inspect_range(&rig.state).unwrap();
    let mut rig = parked(Rig::new(None));
    let before = inspect(&rig).geometry;
    assert_eq!(before.decimation, PARKED);
    rig.bookmarks(list());
    assert_eq!(inspect(&rig).geometry, before);
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert_eq!(inspect(&rig).geometry, before);
    let _events = range::start(&mut rig, range::far());
    assert_eq!(rig.state.frontend.decim_ratio(), PARKED);
    assert_eq!(inspect(&rig).geometry, before);
}
