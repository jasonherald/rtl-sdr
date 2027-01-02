//! The windows of a cluster scan cover what the receiver passes evenly,
//! whatever it did before, and each of their channels is heard.
use super::replay::{Burst, Modulation};
use super::*;
use crate::controller::tests::cluster::scan_lines::{logged, only};
use crate::messages::ClusterStatus;

const FASTEST_RATE: f64 = 10_000_000.0;
/// What an Airspy passes evenly of its 2.5 MHz.
const EVEN_SPAN: i32 = 1_400_000;
/// Thirteen channels in three groups over 1.55 MHz.
const GROUPS: [i32; 13] = [
    -775_000, -750_000, -725_000, -662_500, -625_000, //
    -175_000, -137_500, -100_000, -50_000, //
    575_000, 625_000, 687_500, 775_000,
];

fn channels(offsets: &[i32]) -> Vec<ScannerChannel> {
    offsets.iter().map(|&hz| bookmark(hz)).collect()
}

fn rig(rate: f64) -> (Rig, mpsc::Sender<Burst>) {
    rig_of(SourceType::Airspy, rate)
}

fn rig_of(device: SourceType, rate: f64) -> (Rig, mpsc::Sender<Burst>) {
    let (mut rig, _, signal) = receiver_with_noise(rate, NOISE);
    configure(&mut rig, rate, device);
    (rig, signal)
}

const NOISE: f32 = 0.002;

/// The number of windows and the center of the first.
fn windows(rig: &mut Rig, offsets: &[i32]) -> (usize, u64) {
    rig.ui.try_iter().for_each(drop);
    rig.bookmarks(channels(offsets));
    let windows = rig.ui.try_iter().find_map(|event| match event {
        DspToUi::ClusterScanner(ClusterStatus::Window {
            total, center_hz, ..
        }) => Some((total, center_hz)),
        _ => None,
    });
    windows.expect("a cluster scan")
}

#[test]
fn the_windows_of_a_cluster_scan_do_not_depend_on_the_mode_before_it() {
    type Before = fn(&mut Rig);
    let before: [Before; 6] = [
        |_| {},
        |rig| rig.command(UiToDsp::SetDemodMode(DemodMode::Wfm)),
        |rig| rig.command(UiToDsp::SetDemodMode(DemodMode::Usb)),
        |rig| rig.command(UiToDsp::SetDecimation(1)),
        |rig| {
            // A scan one by one, and then the switch to Cluster.
            rig.command(UiToDsp::UpdateScannerChannels(channels(&GROUPS)));
            rig.command(UiToDsp::SetScannerEnabled(true));
            read_block(rig);
            rig.command(UiToDsp::SetScannerEnabled(false));
            rig.command(tune_request(f64::from(CENTER)));
        },
        |rig| {
            windows(rig, &GROUPS[..3]);
            rig.command(UiToDsp::SetScannerEnabled(false));
        },
    ];
    for (rate, expected) in [(AIRSPY_RATE, 2), (FASTEST_RATE, 1)] {
        let first = windows(&mut rig(rate).0, &GROUPS);
        assert_eq!(first.0, expected);
        for before in before {
            let (mut rig, _signal) = rig(rate);
            before(&mut rig);
            assert_eq!(windows(&mut rig, &GROUPS), first);
        }
    }
}

/// Only the Airspy at 2.5 MS/s has been measured. The others keep a tenth
/// of the rate at each edge free.
#[test]
fn a_cluster_scan_uses_the_span_that_the_receiver_passes_evenly() {
    let tenths = |rate: f64| (rate * 0.8) as i32;
    for (device, rate, span) in [
        (SourceType::Airspy, AIRSPY_RATE, EVEN_SPAN),
        (SourceType::Airspy, FASTEST_RATE, tenths(FASTEST_RATE)),
        (SourceType::RtlSdr, AIRSPY_RATE, tenths(AIRSPY_RATE)),
        (SourceType::RtlSdr, RTL_RATE, tenths(RTL_RATE)),
    ] {
        let apart = span - BANDWIDTH as i32;
        for (distance, expected) in [(apart, 1), (apart + 1, 2)] {
            let (mut rig, _signal) = rig_of(device, rate);
            let lines = logged(|| {
                let first = -distance / 2;
                let found = windows(&mut rig, &[first, first + distance]).0;
                assert_eq!(found, expected, "{device:?} {rate}");
            });
            let [started] = &only(lines, "scan started")[..] else {
                unreachable!("one scan");
            };
            assert_eq!(started.field("span_hz"), Some(&*span.to_string()));
        }
    }
}

/// The channels touch, so the detector finds noise only beyond the ends of
/// the run. A window of the even span still has room for that.
#[test]
fn a_dense_run_of_800_khz_fits_one_even_window() {
    let run: Vec<_> = (1..=64).map(|n| n * STEP).collect();
    assert_eq!(windows(&mut rig(AIRSPY_RATE).0, &run).0, 1);
}

/// Reads until the call at `owner` is heard, or none is.
fn until(rig: &mut Rig, owner: Option<u64>) {
    const MAX_READS: usize = 150;
    for _ in 0..MAX_READS {
        read_block(rig);
        let heard = rig.state.transcription.owner.as_ref();
        if heard.map(|owner| owner.frequency_hz) == owner {
            return;
        }
    }
    unreachable!("the owner did not become {owner:?}");
}

/// The channels lie over the whole even span, and the receiver is tuned only once.
#[test]
fn a_call_on_any_channel_of_a_wide_window_is_heard() {
    const SPREAD: [i32; 5] = [-687_500, -312_500, 25_000, 450_000, 687_500];
    let (mut rig, signal) = rig(AIRSPY_RATE);
    assert_eq!(windows(&mut rig, &SPREAD).0, 1);
    for offset in SPREAD {
        let hz = u64::from(CENTER.strict_add_signed(offset));
        let call = |modulation| Burst {
            hz,
            modulation,
            tone_hz: None,
            start: 0,
            end: usize::MAX,
        };
        signal.send(call(Modulation::Steady(VOICE_HZ))).unwrap();
        until(&mut rig, Some(hz));
        // A read is shorter than an interval of the scan, and can be empty.
        let loud = (0..3).any(|_| {
            read_block(&mut rig);
            let mut audio = rig.state.bufs.audio.iter();
            audio.any(|sample| sample.l.abs() > PCM_FLOOR)
        });
        assert!(loud, "{offset}");
        // The transmitter goes off.
        signal.send(call(Modulation::Hiss(0.0))).unwrap();
        until(&mut rig, None);
    }
    assert_eq!(rig.tunes.try_iter().count(), 1);
}
