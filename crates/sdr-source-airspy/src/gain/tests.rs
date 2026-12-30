use super::*;
use libairspy_rs::TransferError;
use std::cell::RefCell;

/// The driver's text for the failure that the mock gives a write.
const STALLED: &str = "endpoint stalled";

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct Stages {
    lna_agc: bool,
    mixer_agc: bool,
    // Track the preset that programmed each stage. The actual gain
    // table and the five-write sequence belong to libairspy.
    vga: u8,
    mixer: u8,
    lna: u8,
}

#[derive(Default)]
struct Mock {
    stages: RefCell<Stages>,
    writes: std::cell::Cell<usize>,
    stalls: Vec<usize>,
}

impl Mock {
    fn write(&self, apply: impl FnOnce(&mut Stages)) -> Result<(), Error> {
        let n = self.writes.get() + 1;
        self.writes.set(n);
        if self.stalls.contains(&n) {
            return Err(TransferError::Stall.into());
        }
        apply(&mut self.stages.borrow_mut());
        Ok(())
    }
}

impl GainDevice for Mock {
    fn linearity(&self, step: u8) -> Result<(), Error> {
        self.write(|s| s.mixer_agc = false)?;
        self.write(|s| s.lna_agc = false)?;
        self.write(|s| s.vga = step)?;
        self.write(|s| s.mixer = step)?;
        self.write(|s| s.lna = step)
    }

    fn enable_lna_agc(&self) -> Result<(), Error> {
        self.write(|s| s.lna_agc = true)
    }

    fn enable_mixer_agc(&self) -> Result<(), Error> {
        self.write(|s| s.mixer_agc = true)
    }
}

fn live(previous: Profile, stalls: Vec<usize>) -> (GainState, Mock) {
    let mut device = Mock::default();
    previous.program(&device).unwrap();
    device.writes.set(0);
    device.stalls = stalls;
    (
        GainState {
            preference: previous,
            confirmed: Some(previous),
        },
        device,
    )
}

fn writes(profile: Profile) -> usize {
    if profile.manual { 5 } else { 7 }
}

/// How an error names the write of `profile` that failed, counted from 1:
/// five writes of the linearity preset, then one for each AGC loop.
fn stage(profile: Profile, write: usize) -> String {
    match write {
        ..=5 => format!("linearity step {}: ", profile.step),
        6 => "LNA AGC: ".to_owned(),
        _ => "mixer AGC: ".to_owned(),
    }
}

fn transitions() -> [(Profile, Profile); 3] {
    let manual = Profile::default();
    let auto = Profile {
        manual: false,
        ..manual
    };
    let high = Profile {
        step: 21,
        manual: true,
    };
    [(manual, auto), (auto, high), (manual, high)]
}

#[test]
fn airspy_every_partial_write_restores_all_stages_and_allows_retry() {
    for (previous, request) in transitions() {
        for fail in 1..=writes(request) {
            let (mut gain, device) = live(previous, vec![fail]);
            let before = device.stages.borrow().clone();
            let err = gain.update(Some(&device), request).unwrap_err();
            assert!(
                matches!(&err, SourceError::Gain { state: sdr_types::GainState::Restored, cause }
                    if cause.starts_with(&stage(request, fail)) && cause.contains(STALLED)),
                "{err}"
            );
            assert_eq!(*device.stages.borrow(), before);
            assert_eq!(device.writes.get(), fail + writes(previous));
            assert_eq!(gain.preference, previous);
            assert_eq!(gain.confirmed, Some(previous));
            gain.update(Some(&device), request).unwrap();
            assert_eq!(gain.confirmed, Some(request));
            assert_eq!(gain.preference, request);
            assert_eq!(device.stages.borrow().vga, request.step);
            assert_eq!(device.stages.borrow().mixer_agc, !request.manual);
            assert_eq!(device.stages.borrow().lna_agc, !request.manual);
        }
    }
}

#[test]
fn airspy_failed_restore_invalidates_the_session_until_reopen() {
    for (previous, request) in transitions() {
        for fail in 1..=writes(previous) {
            let (mut gain, device) = live(previous, vec![writes(request), writes(request) + fail]);
            let err = gain.update(Some(&device), request).unwrap_err();
            assert!(
                matches!(&err, SourceError::GainRestoreFailed { change, restore }
                    if change.starts_with(&stage(request, writes(request)))
                        && restore.starts_with(&stage(previous, fail))),
                "{err}"
            );
            assert_eq!(gain.preference, previous);
            assert_eq!(gain.confirmed, None);
            assert!(matches!(
                gain.update(Some(&device), previous),
                Err(SourceError::NotRunning)
            ));
            assert_eq!(device.writes.get(), writes(request) + fail);
        }
    }
}

impl BiasDevice for Mock {
    fn bias(&self, enabled: bool) -> Result<(), Error> {
        assert!(!enabled, "unexpected bias-T enable");
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Error> {
        Ok(())
    }

    fn streaming(&self) -> bool {
        true
    }
}

#[test]
fn airspy_start_programs_all_stages_before_rx_and_aborts_on_any_stall() {
    for manual in [true, false] {
        let profile = Profile { step: 21, manual };
        for fail in 0..=writes(profile) {
            let device = Mock {
                stalls: vec![fail],
                ..Default::default()
            };
            let mut started = false;
            let result = profile.start_session(
                Session::new(device, None),
                false,
                |device| {
                    assert_eq!(device.writes.get(), 0);
                    Ok(2_500_000)
                },
                |device, rate| {
                    started = true;
                    assert_eq!(rate, 2_500_000);
                    assert_eq!(device.writes.get(), writes(profile));
                    assert_eq!(
                        *device.stages.borrow(),
                        Stages {
                            lna_agc: !manual,
                            mixer_agc: !manual,
                            vga: 21,
                            mixer: 21,
                            lna: 21,
                        }
                    );
                    Ok(())
                },
            );
            if fail == 0 {
                assert!(started);
                assert!(result.is_ok());
            } else {
                assert!(!started);
                let named = format!("Airspy gain setup failed: {}", stage(profile, fail));
                assert!(matches!(result, Err(SourceError::OpenFailed(e))
                    if e.starts_with(&named) && e.contains(STALLED)));
            }
        }
    }
}
