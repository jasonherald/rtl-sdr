//! What the user reads after one unplug, whichever request finds it
//! (#1057): the lost connection, once, and nothing else.
use super::range::{begin, far, start};
use super::*;
use crate::messages::{AirspyUnit, ClusterStatus, GainEdit, GainEditId, RateEditId};
use sdr_scanner::range::sweep::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const AIRSPY_SERIAL: std::num::NonZeroU64 = std::num::NonZeroU64::MIN;
const RTL_SERIAL: &str = "unit-A";
const SATELLITE_HZ: f64 = 137_900_000.0;
const STATION_HZ: u64 = 14_230_000;
/// The rig's own rate, and one that ACARS can lock an Airspy at.
const RATES_HZ: [f64; 2] = [RATE as f64, 10_000_000.0];
const CLAUSE: &str = " Antenna power stays on only if the receiver still has power.";

/// A receiver that works until it is unplugged. After that it refuses
/// every request, and the read.
struct Cable {
    inner: Box<dyn Source>,
    pulled: Arc<AtomicBool>,
    /// An Airspy has to send requests to stop. An RTL-SDR only ends its
    /// reader.
    stop_sends: bool,
    rate_hz: f64,
}

impl Cable {
    fn check(&self) -> Result<(), SourceError> {
        if self.pulled.load(Ordering::Acquire) {
            return Err(SourceError::Disconnected {
                cause: "gone".into(),
            });
        }
        Ok(())
    }
}

impl Source for Cable {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn start(&mut self) -> Result<(), SourceError> {
        self.check()
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        if self.stop_sends {
            self.check()?;
        }
        Ok(())
    }
    fn tune(&mut self, _hz: f64) -> Result<(), SourceError> {
        self.check()
    }
    fn tune_now(&mut self, hz: f64) -> Result<(), SourceError> {
        self.check()?;
        let tuned = self.inner.tune_now(hz);
        // A test that has a tune refused wants the unplug right after it.
        self.pulled.fetch_or(tuned.is_err(), Ordering::AcqRel);
        tuned
    }
    fn tune_fresh(&mut self, hz: f64) -> Result<(), SourceError> {
        self.check()?;
        self.inner.tune_fresh(hz)
    }
    fn read_segment(&self) -> Option<u64> {
        self.inner.read_segment()
    }
    fn tuner_bands(&self) -> &[std::ops::RangeInclusive<u32>] {
        self.inner.tuner_bands()
    }
    fn sample_rates(&self) -> &[f64] {
        &RATES_HZ
    }
    fn sample_rate(&self) -> f64 {
        self.rate_hz
    }
    fn set_sample_rate(&mut self, hz: f64) -> Result<(), SourceError> {
        self.check()?;
        self.rate_hz = hz;
        Ok(())
    }
    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        self.inner.iq_loss()
    }
    fn read_samples(
        &mut self,
        output: &mut [Complex],
        max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, SourceError> {
        self.check()?;
        self.inner.read_samples(output, max_wait)
    }
    fn set_converter_offset(&mut self, _hz: f64) -> Result<(), SourceError> {
        self.check()
    }
    fn set_gain(&mut self, _tenths: i32) -> Result<(), SourceError> {
        self.check()
    }
    fn set_gain_mode(&mut self, _manual: bool) -> Result<(), SourceError> {
        self.check()
    }
    fn set_gain_by_index(&mut self, _index: u32) -> Result<(), SourceError> {
        self.check()
    }
    fn set_gain_profile(&mut self, _manual: bool, _tenths: i32) -> Result<(), SourceError> {
        self.check()
    }
    fn set_rtl_agc(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.check()
    }
    fn set_ppm_correction(&mut self, _ppm: i32) -> Result<(), SourceError> {
        self.check()
    }
    fn set_direct_sampling(&mut self, _mode: i32) -> Result<(), SourceError> {
        self.check()
    }
    fn set_offset_tuning(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.check()
    }
    fn rtl_serial(&self) -> Option<&str> {
        Some(RTL_SERIAL)
    }
    fn set_bias_tee(&mut self, _enabled: bool) -> Result<(), SourceError> {
        self.check()
    }
}

/// A text on the screen, and whether it stays until it is dismissed.
pub(in crate::controller::tests) type Shown = (bool, String);

/// What `sdr-ui` shows for each event, as `handle_dsp_message` does it.
pub(in crate::controller::tests) fn shown(event: DspToUi) -> Option<Shown> {
    match event {
        DspToUi::ReceiverReleaseFailed(text) => Some((true, text)),
        DspToUi::ReceiverFailed(text) | DspToUi::Error(text) => Some((false, text)),
        DspToUi::ScannerTuneLost(text) => text.map(|text| (false, text)),
        DspToUi::SatelliteTuneResult(Err(error)) if !error.already_told() => {
            Some((false, error.to_string()))
        }
        DspToUi::WefaxTuneResult {
            result: Err(text),
            told: false,
            ..
        } => Some((false, format!("WEFAX scan stopped. {text}"))),
        DspToUi::ClusterScanner(ClusterStatus::Failed(reason)) => {
            Some((false, format!("Cluster scan stopped · {reason}")))
        }
        DspToUi::AcarsEnabledChanged(Err(error)) if !error.already_told() => {
            Some((false, format!("ACARS: {error}")))
        }
        _ => None,
    }
}

impl Rig {
    /// Everything that the events so far have put on the screen.
    pub(super) fn texts(&self) -> Vec<Shown> {
        self.ui.try_iter().filter_map(shown).collect()
    }
}

/// A live receiver of `kind`, its antenna power as acknowledged.
fn live(kind: SourceType, powered: bool) -> (Rig, Arc<AtomicBool>) {
    let mut rig = match kind {
        SourceType::Airspy => Rig::new(None),
        _ => rtl::rig(None, false),
    };
    let pulled = Arc::new(AtomicBool::new(false));
    let inner = rig.state.source.take().expect("rig has a receiver");
    rig.state.source = Some(Box::new(Cable {
        inner,
        pulled: Arc::clone(&pulled),
        stop_sends: kind == SourceType::Airspy,
        rate_hz: f64::from(RATE),
    }));
    rig.state.airspy.unit = AirspyUnit::Serial(AIRSPY_SERIAL);
    if powered {
        let preferences = &mut rig.state.bias.preferences;
        preferences.airspy.insert(AIRSPY_SERIAL);
        preferences.rtl.insert(RTL_SERIAL.into());
    }
    bias::opened(&mut rig.state, &rig.tx);
    (rig, pulled)
}

fn lost(kind: SourceType, powered: bool) -> Shown {
    let named = match kind {
        SourceType::Airspy => "Airspy 0000000000000001",
        _ => "RTL-SDR unit-A",
    };
    let clause = if powered { CLAUSE } else { "" };
    (
        powered,
        format!("The connection to {named} was lost.{clause}"),
    )
}

struct Entry {
    name: &'static str,
    /// What runs before the unplug.
    before: fn(&mut Rig),
    /// What finds it.
    finds: fn(&mut Rig),
}

fn nothing(_: &mut Rig) {}

fn search(rig: &mut Rig) {
    // The panel would hold them. Without a reader the search ends.
    std::mem::forget(start(rig, far()));
    assert_ne!(rig.state.center_freq, f64::from(CENTER));
}

fn bookmark_scan(rig: &mut Rig) {
    rig.command(UiToDsp::UpdateScannerChannels(far_bookmarks()));
    start_bookmark_scan(rig);
    assert_ne!(rig.state.center_freq, f64::from(CENTER));
}

/// Outside the capture, so that the scan leaves the manual center.
fn far_bookmarks() -> Vec<ScannerChannel> {
    const FAR_HZ: i32 = 4_000_000;
    vec![bookmark(FAR_HZ)]
}

fn start_bookmark_scan(rig: &mut Rig) {
    rig.command(UiToDsp::StartBookmarkCluster {
        source_id: rig.state.source_id,
        priority_interruption: false,
    });
}

fn tune(rig: &mut Rig) {
    rig.command(UiToDsp::Tune {
        id: 1,
        freq_hz: 107_000_000.0,
    });
}

fn toggle_bias(rig: &mut Rig, enabled: bool) {
    bias::selection_changed(&mut rig.state, &rig.tx);
    let events: Vec<_> = rig.ui.try_iter().collect();
    let status = events.into_iter().rev().find_map(|event| match event {
        DspToUi::BiasTeeStatus(status) => Some(status),
        _ => None,
    });
    let status = status.expect("a bias-T status");
    bias::toggle(&mut rig.state, &rig.tx, &status, enabled);
}

fn stop_search(rig: &mut Rig) {
    rig.command(UiToDsp::RangeSearch(Command::Stop { session: 1 }));
}

fn satellite(rig: &mut Rig) {
    rig.command(UiToDsp::TrySatelliteTune(SATELLITE_HZ));
}

fn wefax(rig: &mut Rig) {
    rig.command(UiToDsp::TryWefaxTune {
        id: 1,
        freq_hz: STATION_HZ,
    });
}

fn rate(rig: &mut Rig) {
    rig.command(UiToDsp::SetSampleRate {
        id: RateEditId(1),
        rate_hz: 10_000_000.0,
    });
}

fn acars(rig: &mut Rig) {
    rig.command(UiToDsp::SetAcarsEnabled(true));
    assert!(rig.state.acars.pre_lock.is_some(), "ACARS did not engage");
}

/// The entry points that both receivers share.
const ENTRIES: &[Entry] = &[
    Entry {
        name: "read",
        before: nothing,
        finds: nothing,
    },
    Entry {
        name: "manual tune",
        before: nothing,
        finds: tune,
    },
    Entry {
        name: "converter offset",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetConverterOffset(120_000_000.0)),
    },
    Entry {
        name: "sample rate",
        before: nothing,
        finds: rate,
    },
    Entry {
        name: "scanner hop",
        before: |rig| rig.command(UiToDsp::UpdateScannerChannels(vec![bookmark(OFFSET)])),
        finds: |rig| rig.command(UiToDsp::SetScannerEnabled(true)),
    },
    Entry {
        name: "tune during Range Search",
        before: search,
        finds: tune,
    },
    Entry {
        name: "Range Search restore",
        before: search,
        finds: stop_search,
    },
    Entry {
        name: "Range Search start",
        before: nothing,
        finds: |rig| drop(begin(rig, 1, far())),
    },
    Entry {
        name: "cluster scan start",
        before: |rig| rig.command(UiToDsp::UpdateScannerChannels(far_bookmarks())),
        finds: start_bookmark_scan,
    },
    Entry {
        name: "cluster restore",
        before: bookmark_scan,
        finds: |rig| rig.command(UiToDsp::SetScannerEnabled(false)),
    },
    Entry {
        name: "cluster restore for an edit",
        before: bookmark_scan,
        finds: |rig| rig.command(UiToDsp::UpdateScannerChannels(vec![bookmark(OFFSET)])),
    },
    Entry {
        name: "satellite tune",
        before: nothing,
        finds: satellite,
    },
    Entry {
        name: "satellite tune during a cluster scan",
        before: bookmark_scan,
        finds: satellite,
    },
    Entry {
        name: "satellite restore",
        before: |rig| rig.state.wefax.handoff = Some(WefaxHandoff::Tuned),
        finds: |rig| rig.command(UiToDsp::RestoreSatelliteTune(f64::from(CENTER))),
    },
    Entry {
        name: "WEFAX tune",
        before: nothing,
        finds: wefax,
    },
    Entry {
        name: "ACARS on",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetAcarsEnabled(true)),
    },
    Entry {
        name: "ACARS off",
        before: acars,
        finds: |rig| rig.command(UiToDsp::SetAcarsEnabled(false)),
    },
    Entry {
        name: "read with ACARS on",
        before: acars,
        finds: nothing,
    },
    Entry {
        name: "Stop with ACARS on",
        before: acars,
        finds: |rig| rig.command(UiToDsp::Stop),
    },
];

const AIRSPY_ONLY: &[Entry] = &[
    Entry {
        name: "gain",
        before: nothing,
        finds: |rig| {
            rig.command(UiToDsp::SetAirspyGain {
                id: GainEditId(1),
                edit: GainEdit::Step(3),
            });
        },
    },
    Entry {
        name: "Stop",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::Stop),
    },
];

const RTL_ONLY: &[Entry] = &[
    Entry {
        name: "gain",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetGain(30.0)),
    },
    Entry {
        name: "gain by index",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetGainByIndex(0)),
    },
    Entry {
        name: "tuner AGC",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetAgc(true)),
    },
    Entry {
        name: "RTL AGC",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetRtlAgc(true)),
    },
    Entry {
        name: "PPM correction",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetPpmCorrection(1)),
    },
    Entry {
        name: "direct sampling",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetDirectSampling(0)),
    },
    Entry {
        name: "offset tuning",
        before: nothing,
        finds: |rig| rig.command(UiToDsp::SetOffsetTuning(true)),
    },
];

/// Everything on the screen from the unplug to the end of the session. A
/// request that leaves the source open is followed by the next read.
fn texts(entry: &Entry, kind: SourceType, powered: bool) -> Vec<Shown> {
    let (mut rig, pulled) = live(kind, powered);
    (entry.before)(&mut rig);
    assert!(rig.state.running, "{}", entry.name);
    rig.ui.try_iter().for_each(drop);
    pulled.store(true, Ordering::Release);
    (entry.finds)(&mut rig);
    if rig.state.running {
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
    }
    assert!(
        !rig.state.running && rig.state.source.is_none(),
        "{}",
        entry.name
    );
    rig.texts()
}

/// The panel's own line says that the search ended, not why in the words
/// of the driver, and the same as after a read that finds the unplug.
#[test]
fn unplugged_search_ends_with_the_status_line_of_a_lost_receiver() {
    use crate::messages::RangeEventKind as Event;
    let finds: [fn(&mut Rig); 4] = [nothing, tune, satellite, stop_search];
    let assert_ended = |events: crate::messages::RangeEvents| {
        let last = events.try_iter().last().expect("a terminal event").kind;
        assert!(
            matches!(&last, Event::Failed(text) | Event::Rejected(text)
                if text == "Range Search lost the receiver"),
            "{last:?}"
        );
    };
    for kind in [SourceType::Airspy, SourceType::RtlSdr] {
        for find in finds {
            let (mut rig, pulled) = live(kind, true);
            let events = start(&mut rig, far());
            pulled.store(true, Ordering::Release);
            find(&mut rig);
            if rig.state.running {
                process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
            }
            assert_ended(events);
        }
        let (mut rig, pulled) = live(kind, true);
        pulled.store(true, Ordering::Release);
        assert_ended(begin(&mut rig, 1, far()));
    }
}

fn assert_each_shows_the_lost_connection_alone(kind: SourceType, entries: &[&[Entry]]) {
    let mut wrong = Vec::new();
    for entry in entries.iter().copied().flatten() {
        for powered in [true, false] {
            let read = texts(entry, kind, powered);
            if read != [lost(kind, powered)] {
                wrong.push(format!("{} (power {powered}): {read:#?}", entry.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{kind:?}\n{}", wrong.join("\n"));
}

#[test]
fn unplugged_airspy_shows_one_text_whatever_finds_it() {
    assert_each_shows_the_lost_connection_alone(SourceType::Airspy, &[ENTRIES, AIRSPY_ONLY]);
}

#[test]
fn unplugged_rtl_sdr_shows_one_text_whatever_finds_it() {
    assert_each_shows_the_lost_connection_alone(SourceType::RtlSdr, &[ENTRIES, RTL_ONLY]);
}

/// A bias-T request leaves power unknown, whatever it was before.
#[test]
fn unplugged_receiver_found_by_the_bias_switch_shows_one_text() {
    const TOGGLES: [Entry; 2] = [
        Entry {
            name: "bias-T on",
            before: nothing,
            finds: |rig| toggle_bias(rig, true),
        },
        Entry {
            name: "bias-T off",
            before: nothing,
            finds: |rig| toggle_bias(rig, false),
        },
    ];
    for kind in [SourceType::Airspy, SourceType::RtlSdr] {
        for entry in &TOGGLES {
            for powered in [true, false] {
                assert_eq!(
                    texts(entry, kind, powered),
                    [lost(kind, true)],
                    "{kind:?} {}",
                    entry.name
                );
            }
        }
    }
}

/// The tune is refused by a receiver that is still there. The return to
/// the manual center finds it gone, and the reply is not a second text.
#[test]
fn unplugged_between_a_refused_satellite_tune_and_the_restore_shows_one_text() {
    let (mut rig, _pulled) = live(SourceType::Airspy, true);
    bookmark_scan(&mut rig);
    rig.ui.try_iter().for_each(drop);
    let refusal = SourceError::TuneFailed("PLL unlocked".into());
    rig.reject.send(refusal).unwrap();
    satellite(&mut rig);
    assert!(!rig.state.running);
    assert_eq!(rig.texts(), [lost(SourceType::Airspy, true)]);
}
