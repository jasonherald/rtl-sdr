//! Controller coverage of #1135, including rejection after a shared FFT.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Signal {
    count: u16,
    pub(super) hz: i32,
    dense: bool,
    owner: Option<i32>,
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
        if let Some(owner) = &state.transcription.owner {
            let hz = self.expected().expect("owner on an off-grid control");
            assert_eq!(owner.frequency_hz, u64::from(CENTER.strict_add_signed(hz)));
        }
    }

    pub(super) fn expected(self) -> Option<i32> {
        self.owner
    }
}

/// Keeps a tenth of any rate free at each edge, so that 64 channels fit one
/// window at the manual center. The even span of an Airspy is narrower.
pub(super) const RECEIVER: SourceType = SourceType::RtlSdr;

fn check_signal(signal: Signal) {
    let scene = Scene::Grid(signal);
    let m = run(AIRSPY_RATE, RECEIVER, Mode::Cluster, scene);
    check(&m, AIRSPY_RATE, Mode::Cluster, scene);
}

#[test]
fn every_center_owns_its_call_with_display_off() {
    for dense in [false, true] {
        for index in 0..64 {
            let hz = if dense {
                (index + 1) * STEP
            } else {
                (2 * index - 63) * STEP
            };
            check_signal(Signal {
                count: 64,
                hz,
                dense,
                owner: Some(hz),
            });
        }
    }
}

#[test]
fn adjacent_and_halfway_carriers_do_not_open_a_channel() {
    for hz in [STEP / 2, STEP * 32 + STEP / 2, STEP * 65] {
        check_signal(Signal {
            count: 64,
            hz,
            dense: true,
            owner: None,
        });
    }
}

#[test]
fn off_center_carriers_open_only_the_nearest_channel() {
    let center = STEP * 32;
    for error in [-5_000, -4_000, 4_000, 5_000] {
        check_signal(Signal {
            count: 64,
            hz: center + error,
            dense: true,
            owner: Some(center),
        });
    }
}

pub(super) fn dense(count: u16) -> Scene {
    Scene::Grid(Signal {
        count,
        hz: STEP,
        dense: true,
        owner: Some(STEP),
    })
}
