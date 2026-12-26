use super::*;
use std::cell::RefCell;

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
    fn write(&self, apply: impl FnOnce(&mut Stages)) -> Result<(), String> {
        let n = self.writes.get() + 1;
        self.writes.set(n);
        if self.stalls.contains(&n) {
            return Err(format!("USB stalled at {n}"));
        }
        apply(&mut self.stages.borrow_mut());
        Ok(())
    }
}

impl GainDevice for Mock {
    fn linearity(&self, step: u8) -> Result<(), String> {
        self.write(|s| s.mixer_agc = false)?;
        self.write(|s| s.lna_agc = false)?;
        self.write(|s| s.vga = step)?;
        self.write(|s| s.mixer = step)?;
        self.write(|s| s.lna = step)
    }

    fn enable_lna_agc(&self) -> Result<(), String> {
        self.write(|s| s.lna_agc = true)
    }

    fn enable_mixer_agc(&self) -> Result<(), String> {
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
            assert!(err.to_string().contains("USB stalled"));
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
            assert!(matches!(err, SourceError::GainRestoreFailed { .. }));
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
    fn bias(&self, enabled: bool) -> Result<(), String> {
        assert!(!enabled, "unexpected bias-T enable");
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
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
                assert!(matches!(result, Err(SourceError::OpenFailed(e))
                    if e.contains("gain setup failed") && e.contains("USB stalled")));
            }
        }
    }
}
