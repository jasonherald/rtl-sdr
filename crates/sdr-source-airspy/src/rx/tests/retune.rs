use super::*;

/// Hertz in a megahertz, and samples a second in a megasample a second.
const MILLION: f64 = 1_000_000.0;

#[test]
fn successful_changes_exclude_the_partial_block_queue_and_late_callbacks() {
    for (previous, target) in TARGETS {
        let (mut device, mut slot) = pending();
        let stream_rate = slot.as_ref().expect("started").rate;
        let rate =
            Stream::change(&mut slot, &mut device, asked(previous), asked(target)).expect("change");
        assert_eq!(
            rate,
            match target {
                Setting::RateIndex(index) => rate_of(index),
                // A tune keeps the rate that the run started at.
                Setting::Frequency(_) => stream_rate,
            }
        );
        assert_eq!(device.changes, [target]);
        let mut stream = slot.expect("restarted");
        assert!(!device.callbacks[0](&Samples::Float32(&[-1.0; 2]), 0));
        assert_eq!(read(&mut stream), None);
        settle(&mut device, &mut stream, false);
        deliver(&mut device, 3, -0.125);
        assert_eq!(read(&mut stream), Some(Complex::new(-0.25, -0.25)));
    }
}

#[test]
fn fresh_tune_at_the_same_center_retires_the_partial_block_and_callbacks() {
    let (mut device, mut slot) = pending();
    let previous = Setting::Frequency(100_000_000);
    Stream::change_fresh(&mut slot, &mut device, asked(previous), asked(previous))
        .expect("new generation");
    let mut stream = slot.expect("restarted");
    assert_eq!(device.changes, [previous]);
    assert!(!device.callbacks[0](&Samples::Float32(&[-1.0; 2]), 0));
    assert_eq!(read(&mut stream), None);
    settle(&mut device, &mut stream, false);
    deliver(&mut device, 3, -0.125);
    assert_eq!(read(&mut stream), Some(Complex::new(-0.25, -0.25)));
}

#[test]
fn same_hardware_target_preserves_the_partial_block_and_queue() {
    for (previous, _) in TARGETS {
        let (mut device, mut slot) = pending();
        Stream::change(&mut slot, &mut device, asked(previous), asked(previous))
            .expect("unchanged");
        let mut stream = slot.expect("stream kept");
        assert_eq!(
            stream
                .read(&mut vec![Complex::default(); 65_536], Duration::ZERO)
                .expect("remainder"),
            65_528
        );
        assert_eq!(read(&mut stream), Some(Complex::new(1.0, 1.0)));
        assert_eq!(device.changes, Vec::<Setting>::new());
        assert_eq!(device.callbacks.len(), 1);
    }
}

/// A change whose own request stalled is reported as that setting's
/// failure. One whose restart stalled is reported as a failed start.
fn names_the_failed_step(error: &SourceError, target: Setting, write: bool) -> bool {
    match (error, target) {
        (SourceError::OpenFailed(why), _) => {
            !write && why.starts_with("Could not start reception: ")
        }
        // Without a converter the frequency on display is the tuner's.
        (SourceError::TuneFailed(why), Setting::Frequency(hz)) => {
            write && why.starts_with(&format!("{:.3} MHz: ", f64::from(hz) / MILLION))
        }
        (SourceError::InvalidParameter(why), Setting::RateIndex(index)) => {
            let msps = f64::from(rate_of(index)) / MILLION;
            write
                && why.starts_with(&format!(
                    "Could not set the sample rate to {msps:.1} Msps: "
                ))
        }
        _ => false,
    }
}

#[test]
fn failed_control_or_restart_reapplies_the_previous_setting_with_fresh_iq() {
    for (previous, target) in TARGETS {
        for write in [true, false] {
            let (mut device, mut slot) = pending();
            device.fail_write.push_back(write);
            device.fail_start.push_back(!write);
            let err = Stream::change(&mut slot, &mut device, asked(previous), asked(target))
                .expect_err("failed change");
            assert!(names_the_failed_step(&err, target, write), "{err}");
            assert_eq!(device.changes, [target, previous]);
            let mut stream = slot.expect("recovered");
            assert_eq!(stream.rate, 2_500_000);
            settle(&mut device, &mut stream, false);
            deliver(&mut device, 1, -0.25);
            assert_eq!(read(&mut stream), Some(Complex::new(-0.5, -0.5)));
        }
    }
}

#[test]
fn failed_stop_or_failed_restoration_cannot_deliver_more_samples() {
    for (previous, target) in TARGETS {
        for failed_stop in [true, false] {
            let (mut device, mut slot) = pending();
            device.ending.off_failures = usize::from(failed_stop);
            device.fail_write.extend([true, true]);
            assert!(matches!(
                Stream::change(&mut slot, &mut device, asked(previous), asked(target)),
                Err(SourceError::TuneRestoreFailed { .. })
            ));
            assert!(slot.is_none());
        }
    }
}

#[test]
fn live_bias_edit_drops_partial_queued_and_in_flight_samples() {
    let (mut device, slot) = pending();
    let mut stream = slot.expect("live");
    stream.pause();
    deliver(&mut device, 1, -1.0);
    stream.resume(true);
    settle(&mut device, &mut stream, true);
    deliver(&mut device, 1, 0.25);
    assert_eq!(read(&mut stream), Some(Complex::new(0.5, 0.5)));
}
