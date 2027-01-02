//! The windows of a cluster scan cover the receiver's span, whatever the
//! receiver did before, and each of their channels is heard.
use super::replay::{Burst, Modulation};
use super::*;
use crate::controller::tests::cluster::scan_lines::{logged, only};
use crate::messages::ClusterStatus;

const FASTEST_RATE: f64 = 10_000_000.0;
/// Of the 2.5 MHz, without a tenth at each edge.
const GUARDED_SPAN: i32 = 2_000_000;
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
    let (mut rig, _, signal) = receiver_with_noise(rate, NOISE);
    configure(&mut rig, rate, SourceType::Airspy);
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
    for rate in [AIRSPY_RATE, FASTEST_RATE] {
        for before in before {
            let (mut rig, _signal) = rig(rate);
            before(&mut rig);
            assert_eq!(windows(&mut rig, &GROUPS), (1, u64::from(CENTER)));
        }
    }
}

#[test]
fn a_cluster_scan_uses_the_guarded_capture_span() {
    let filter = BANDWIDTH as i32;
    let apart = GUARDED_SPAN - filter;
    for (distance, expected) in [(apart, 1), (apart + 1, 2)] {
        let (mut rig, _signal) = rig(AIRSPY_RATE);
        let lines = logged(|| {
            let first = -distance / 2;
            assert_eq!(windows(&mut rig, &[first, first + distance]).0, expected);
        });
        let [started] = &only(lines, "scan started")[..] else {
            unreachable!("one scan");
        };
        let span = GUARDED_SPAN.to_string();
        assert_eq!(started.field("span_hz"), Some(&*span));
    }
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

/// The channels lie 1.6 MHz apart, and the receiver is tuned only once.
#[test]
fn a_call_on_any_channel_of_a_wide_window_is_heard() {
    const SPREAD: [i32; 5] = [-800_000, -312_500, 25_000, 450_000, 800_000];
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
