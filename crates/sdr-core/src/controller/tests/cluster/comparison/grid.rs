//! Controller coverage of #1135, including rejection after a shared FFT.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Signal {
    count: u16,
    pub(super) hz: i32,
    dense: bool,
}

impl Signal {
    // Place the packed grid above DC so the bookmark rotation can retain
    // the manual center at both rates. The sparse control matches Wide.
    fn offset(self, index: i32) -> i32 {
        if self.dense {
            (index + 1) * STEP
        } else {
            (2 * index + 1 - i32::from(self.count)) * STEP
        }
    }

    pub(super) fn label(self) -> String {
        let layout = if self.dense { "Dense" } else { "Wide" };
        format!("{layout}({})", self.count)
    }

    pub(super) fn channels(self) -> Vec<ScannerChannel> {
        (0..i32::from(self.count))
            .map(|i| bookmark(self.offset(i)))
            .collect()
    }

    // Check ownership on every read, including any period after the first
    // audible hit. An off-grid negative control must never acquire an owner.
    pub(super) fn check_owner(self, state: &DspState) {
        if let Some(owner) = &state.transcript_owner {
            let hz = self.expected().expect("owner on an off-grid control");
            assert_eq!(owner.frequency_hz, u64::from(CENTER.strict_add_signed(hz)));
        }
    }

    pub(super) fn expected(self) -> Option<i32> {
        (0..i32::from(self.count))
            .any(|i| self.offset(i) == self.hz)
            .then_some(self.hz)
    }
}

fn check_centers(indices: &[i32]) {
    for dense in [false, true] {
        let mut signal = Signal {
            count: 64,
            hz: 0,
            dense,
        };
        for &index in indices {
            signal.hz = signal.offset(index);
            let scene = Scene::Grid(signal);
            let m = run(AIRSPY_RATE, SourceType::Airspy, Mode::Cluster, scene);
            check(&m, AIRSPY_RATE, Mode::Cluster, scene);
        }
    }
}

#[test]
fn edge_and_middle_calls_open_the_correct_channel_with_display_off() {
    check_centers(&[0, 31, 32, 63]);
}

#[test]
fn adjacent_and_halfway_carriers_do_not_open_a_channel() {
    for hz in [STEP / 2, STEP * 32 + STEP / 2, STEP * 65] {
        let scene = Scene::Grid(Signal {
            count: 64,
            hz,
            dense: true,
        });
        let m = run(AIRSPY_RATE, SourceType::Airspy, Mode::Cluster, scene);
        check(&m, AIRSPY_RATE, Mode::Cluster, scene);
    }
}

#[test]
#[ignore = "full release sweep of both 64-channel grids"]
fn every_center_owns_its_call() {
    check_centers(&(0..64).collect::<Vec<_>>());
}

#[test]
#[ignore = "release comparison with the Wide scaling control"]
fn dense_channel_scaling() {
    for &rate in sdr_source_airspy::DEFAULT_SAMPLE_RATES {
        for count in [2, 8, 32, 64] {
            let scene = Scene::Grid(Signal {
                count,
                hz: STEP,
                dense: true,
            });
            let m = run(rate, SourceType::Airspy, Mode::Cluster, scene);
            eprintln!(
                "\n{}",
                measurement_row(&m, rate, SourceType::Airspy, Mode::Cluster, scene)
            );
            check(&m, rate, Mode::Cluster, scene);
        }
    }
}
