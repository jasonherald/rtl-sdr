#![allow(
    clippy::float_cmp,
    reason = "asserted rates are copied verbatim (no arithmetic), so exact \
              comparison is the correct check"
)]
//! Hardware-free unit tests: sample conversion, gain-ladder mapping,
//! rate clamping, and the bridge / drain bookkeeping.

use libairspy_rs::conversion::Samples;

use super::*;
pub(crate) mod logged;
mod simulated;

/// The serial of a selected unit. Zero is not one, and no test can pass it.
pub(crate) fn unit(serial: u64) -> NonZeroU64 {
    NonZeroU64::new(serial).expect("a nonzero serial")
}

/// Fixture rates mirroring the R2 firmware table (IQ, Hz).
const R2_RATES: &[f64] = &[2_500_000.0, 10_000_000.0];

#[test]
fn convert_samples_pairs_interleaved_iq_at_pipeline_fullscale() {
    // A full-scale tone leaves the driver's IQ conversion with magnitude
    // 0.5, and the pipeline's fullscale is 1.0. The driver's simulated
    // radio cannot send a tone, so this pins the scaling alone. The
    // conversion itself is pinned to the C code by the driver's test
    // `matches_c_golden_vectors_bit_for_bit` (`iqconverter_float.rs`).
    let raw = [0.5_f32, -0.5, 0.25, -0.25];
    let mut out = [Complex::new(0.0, 0.0); 4];
    let n = convert_samples(&raw, &mut out);
    assert_eq!(n, 2);
    assert_eq!(out[0], Complex::new(1.0, -1.0));
    assert_eq!(out[1], Complex::new(0.5, -0.5));
}

#[test]
fn convert_samples_bounded_by_output() {
    let raw = [1.0_f32; 8];
    let mut out = [Complex::new(0.0, 0.0); 3];
    assert_eq!(convert_samples(&raw, &mut out), 3);
}

#[test]
fn convert_samples_ignores_trailing_odd_value() {
    let raw = [1.0_f32, 2.0, 3.0];
    let mut out = [Complex::new(0.0, 0.0); 4];
    assert_eq!(convert_samples(&raw, &mut out), 1);
}

#[test]
fn linearity_step_round_trips_through_tenths() {
    for (i, &tenths) in LINEARITY_GAIN_TENTHS.iter().enumerate() {
        #[allow(clippy::cast_possible_truncation, reason = "ladder has 22 entries")]
        let expected = i as u8;
        assert_eq!(linearity_step_from_tenths(tenths), expected);
    }
}

#[test]
fn linearity_step_clamps_out_of_range_dispatches() {
    assert_eq!(linearity_step_from_tenths(-50), 0);
    assert_eq!(linearity_step_from_tenths(9_999), LINEARITY_GAIN_STEPS - 1);
}

#[test]
fn nearest_rate_exact_match() {
    assert_eq!(
        nearest_supported_rate(R2_RATES, 10_000_000.0),
        Some(10_000_000.0)
    );
}

#[test]
fn nearest_rate_clamps_rtl_era_persisted_value() {
    // A persisted RTL 2.4 Msps must map to the R2's 2.5 Msps, not
    // fail Play.
    assert_eq!(
        nearest_supported_rate(R2_RATES, 2_400_000.0),
        Some(2_500_000.0)
    );
}

#[test]
fn nearest_rate_empty_table_is_none() {
    assert_eq!(nearest_supported_rate(&[], 1.0), None);
}

#[test]
fn nearest_rate_preserves_firmware_indices_and_whole_hz() {
    let rates = [10_000_000.0, 2_500_000.0, 768_000.0];
    assert_eq!(
        nearest_rate_entry(&rates, 10_000_000.0),
        Some((0, 10_000_000.0))
    );
    assert_eq!(
        nearest_rate_entry(&rates, 2_499_999.8),
        Some((1, 2_500_000.0))
    );
    assert_eq!(nearest_rate_entry(&rates, 768_000.0), Some((2, 768_000.0)));
}

#[test]
fn gains_table_matches_ladder_length() {
    let source = AirspySource::new();
    assert_eq!(source.gains().len(), usize::from(LINEARITY_GAIN_STEPS));
    // Strictly increasing — the UI's gain-by-index selection depends
    // on a sorted table.
    assert!(source.gains().windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn set_gain_by_index_rejects_out_of_range() {
    let mut source = AirspySource::new();
    let err = source.set_gain_by_index(u32::from(LINEARITY_GAIN_STEPS));
    assert!(matches!(err, Err(SourceError::InvalidParameter(_))));
}

#[test]
fn dispatches_are_remembered_without_a_device() {
    // Gain / mode / bias dispatched before Play must be replayed by
    // the next start() rather than dropped (#626 regression class).
    let mut source = AirspySource::new();
    source.set_device_serial(Some(unit(42)));
    source.set_gain(70).expect("set_gain stores when closed");
    source
        .set_gain_mode(false)
        .expect("set_gain_mode stores when closed");
    source
        .set_bias_tee(true)
        .expect("set_bias_tee stores when closed");
    source.tune(137_900_000.0).expect("tune stores when closed");
    assert_eq!(source.gain.preference.step, 7);
    assert!(!source.gain.preference.manual);
    assert!(source.gain.confirmed.is_none());
    assert!(source.bias_tee);
    assert!((source.frequency - 137_900_000.0).abs() < f64::EPSILON);
    assert_eq!(source.sample_rate(), DEFAULT_SAMPLE_RATES[0]);
}

#[test]
fn read_samples_without_start_reports_not_running() {
    let mut source = AirspySource::new();
    let mut out = [Complex::new(0.0, 0.0); 4];
    assert!(matches!(
        source.read_samples(&mut out, std::time::Duration::ZERO),
        Err(SourceError::NotRunning)
    ));
}

#[test]
fn set_sample_rate_accepts_any_value_when_closed() {
    // Validation happens at start() against the firmware snapshot.
    let mut source = AirspySource::new();
    source
        .set_sample_rate(2_400_000.0)
        .expect("closed-source rate set is deferred validation");
    assert_eq!(source.sample_rate(), 2_400_000.0);
}

// ── bridge_transfer: block delivery + drop accounting ──────────────

#[test]
fn bridge_delivers_float32_blocks_in_order() {
    let (tx, rx) = std::sync::mpsc::sync_channel::<PendingBlock>(4);
    let dropped = Counters::default();
    let block = [0.1_f32, 0.2, 0.3, 0.4];
    assert!(bridge_transfer(&tx, &Samples::Float32(&block), 0, &dropped));
    assert_eq!(rx.recv().expect("block delivered").samples, block.to_vec());
    assert_eq!(dropped.snapshot().total().bridge, 0);
}

#[test]
fn bridge_drops_block_and_counts_when_channel_full() {
    // Bound of 1, prefilled: the DSP is "behind". The bridge must
    // drop (keep streaming = true) and count, never block the
    // driver's consumer thread.
    let (tx, rx) = std::sync::mpsc::sync_channel::<PendingBlock>(1);
    let dropped = Counters::default();
    assert!(bridge_transfer(
        &tx,
        &Samples::Float32(&[1.0, 2.0]),
        0,
        &dropped
    ));
    assert!(bridge_transfer(
        &tx,
        &Samples::Float32(&[3.0, 4.0]),
        0,
        &dropped
    ));
    assert_eq!(dropped.snapshot().total().bridge, 1);
    // The first block survived; the second was dropped.
    assert_eq!(rx.recv().expect("first block").samples, vec![1.0, 2.0]);
    assert!(rx.try_recv().is_err());
}

#[test]
fn bridge_stops_stream_when_receiver_gone() {
    let (tx, rx) = std::sync::mpsc::sync_channel::<PendingBlock>(4);
    drop(rx);
    let dropped = Counters::default();
    assert!(!bridge_transfer(
        &tx,
        &Samples::Float32(&[1.0, 2.0]),
        0,
        &dropped
    ));
}

#[test]
fn bridge_rejects_non_float32_blocks() {
    // The sample type is latched to Float32Iq before start_rx; any
    // other variant is a driver contract violation and must stop the
    // stream rather than feed garbage samples to the DSP.
    let (tx, _rx) = std::sync::mpsc::sync_channel::<PendingBlock>(4);
    let dropped = Counters::default();
    let int_block = [1_i16, 2, 3, 4];
    assert!(!bridge_transfer(
        &tx,
        &Samples::Int16(&int_block),
        0,
        &dropped
    ));
}

#[test]
fn bridge_driver_drop_report_does_not_stop_stream() {
    // Driver-side ring drops are counted separately. The stream
    // must continue and the block still delivers.
    let (tx, rx) = std::sync::mpsc::sync_channel::<PendingBlock>(4);
    let dropped = Counters::default();
    assert!(bridge_transfer(
        &tx,
        &Samples::Float32(&[5.0, 6.0]),
        123,
        &dropped
    ));
    assert_eq!(rx.recv().expect("delivered").samples, vec![5.0, 6.0]);
    assert_eq!(dropped.snapshot().total().driver, 123);
    assert_eq!(dropped.snapshot().total().bridge, 0);
}

// ── Upconverter offset (#848 phase 4) ─────────────────────────────

#[test]
fn converter_offset_shifts_hardware_tune_only() {
    let mut source = AirspySource::new();
    source
        .set_converter_offset(120_000_000.0)
        .expect("offset stores when closed");
    source.tune(10_000_000.0).expect("display tune");
    // Display state stays in display terms…
    assert!((source.frequency - 10_000_000.0).abs() < f64::EPSILON);
    // …while the hardware target carries the offset.
    assert_eq!(
        source.hardware_freq_hz(10_000_000.0).expect("in range"),
        130_000_000
    );
}

#[test]
fn converter_offset_zero_is_identity() {
    let source = AirspySource::new();
    assert_eq!(
        source.hardware_freq_hz(100_000_000.0).expect("in range"),
        100_000_000
    );
}

#[test]
fn converter_offset_out_of_range_is_rejected() {
    let mut source = AirspySource::new();
    // A -90 MHz offset is valid at the 100 MHz default display
    // frequency (hardware 10 MHz)…
    source
        .set_converter_offset(-90_000_000.0)
        .expect("offset valid at current display frequency");
    // …but tuning the display to 10 MHz would put the hardware at
    // -80 MHz — rejected, not wrapped.
    assert!(matches!(
        source.hardware_freq_hz(10_000_000.0),
        Err(SourceError::OutOfTunerRange(_))
    ));
}

#[test]
fn rejected_converter_offset_is_not_retained() {
    // CR round 2 on PR #851 (same contract as the RTL-SDR source): an
    // offset that fails validation for the current display frequency
    // must not be committed.
    let mut source = AirspySource::new();
    source.tune(10_000_000.0).expect("display tune");
    assert!(matches!(
        source.set_converter_offset(-200_000_000.0),
        Err(SourceError::OutOfTunerRange(_))
    ));
    assert_eq!(
        source
            .hardware_freq_hz(10_000_000.0)
            .expect("offset rolled back"),
        10_000_000
    );
    source
        .set_converter_offset(120_000_000.0)
        .expect("valid offset accepted");
    assert_eq!(
        source.hardware_freq_hz(10_000_000.0).expect("in range"),
        130_000_000
    );
}

// ── Serial-number device selection (#848 phase 5) ─────────────────

#[test]
fn device_serial_defaults_to_first_available() {
    let source = AirspySource::new();
    assert_eq!(source.device_serial(), None);
}

#[test]
fn device_serial_dispatch_is_remembered_when_closed() {
    // Selection takes effect at the next start(); with no device open
    // the choice must be stored, not dropped.
    let mut source = AirspySource::new();
    source.set_device_serial(Some(unit(0x1A2B_3C4D_5E6F_7788)));
    assert_eq!(source.device_serial(), Some(unit(0x1A2B_3C4D_5E6F_7788)));
    source.set_device_serial(None);
    assert_eq!(source.device_serial(), None);
}

#[test]
fn serial_formats_as_upper_hex() {
    // The UI shows serials the way airspy_info does: 16 upper-hex
    // digits, zero-padded.
    assert_eq!(
        format_device_serial(0x1A2B_3C4D_5E6F_7788),
        "1A2B3C4D5E6F7788"
    );
    assert_eq!(format_device_serial(0x2A), "000000000000002A");
}

#[test]
fn serial_parse_round_trips_format() {
    assert_eq!(
        parse_device_serial("1A2B3C4D5E6F7788"),
        Some(unit(0x1A2B_3C4D_5E6F_7788))
    );
    // Lowercase input is accepted (hand-edited configs).
    assert_eq!(parse_device_serial("000000000000002a"), Some(unit(0x2A)));
    for invalid in [
        "2a",
        "+123",
        "+000000000000001",
        "0000000000000000",
        "00000000000000001",
        "000000000000000g",
    ] {
        assert_eq!(parse_device_serial(invalid), None, "{invalid}");
    }
    assert_eq!(parse_device_serial(""), None);
    assert_eq!(parse_device_serial("not-hex"), None);
}

#[test]
fn bias_request_cannot_follow_a_changed_or_unknown_serial() {
    let mut source = AirspySource::new();
    assert!(source.set_bias_tee(true).is_err());
    source.set_device_serial(Some(unit(1)));
    source
        .set_bias_tee(true)
        .expect("remember selected receiver");
    source.set_device_serial(Some(unit(2)));
    assert!(!source.bias_tee);
    // Back to no selected unit. A zero serial cannot be passed at all.
    source.set_device_serial(None);
    assert!(source.set_bias_tee(true).is_err());
    assert!(!source.bias_tee);
}

mod power {
    use super::bias::{BiasDevice, Session};
    use super::unit;
    use libairspy_rs::{Error, TransferError};
    use std::cell::{Cell, RefCell};
    use std::num::NonZeroU64;

    /// What the user reads for the failure that the mock gives each
    /// request: bias-T ON stalls, bias-T OFF faults, and the stop finds the
    /// receiver unplugged. A stall reads as the driver's message, and an
    /// unplugged receiver in the adapter's own words.
    const ON_FAILED: &str = "endpoint stalled";
    const STOP_FAILED: &str = "The Airspy was unplugged";

    #[derive(Default)]
    struct Mock {
        calls: RefCell<Vec<&'static str>>,
        fail_on: bool,
        off_failures: Cell<usize>,
        fail_rx: bool,
    }

    impl BiasDevice for &Mock {
        fn streaming(&self) -> bool {
            true
        }
        fn bias(&self, enabled: bool) -> Result<(), Error> {
            self.calls
                .borrow_mut()
                .push(if enabled { "ON" } else { "OFF" });
            if enabled && self.fail_on {
                return Err(TransferError::Stall.into());
            }
            if !enabled && self.off_failures.get() > 0 {
                self.off_failures.set(self.off_failures.get() - 1);
                return Err(TransferError::Fault.into());
            }
            Ok(())
        }

        fn stop(&mut self) -> Result<(), Error> {
            self.calls.borrow_mut().push("stop");
            if self.fail_rx {
                return Err(TransferError::Disconnected.into());
            }
            Ok(())
        }
    }

    #[test]
    fn stop_retries_bias_off_before_stopping_rx() {
        let mock = Mock::default();
        let mut session = Session::new(&mock, None);
        session.set_bias(false).expect("start unpowered");
        session.set_bias(true).expect("live ON");
        mock.off_failures.set(1);
        session.shutdown().expect("OFF retry succeeded");
        assert_eq!(*mock.calls.borrow(), ["OFF", "ON", "OFF", "OFF", "stop"]);
    }

    #[test]
    fn drop_after_successful_or_failed_enable_covers_early_returns() {
        for fail_on in [false, true] {
            let mock = Mock {
                fail_on,
                ..Mock::default()
            };
            let mut session = Session::new(&mock, Some(unit(42)));
            assert_eq!(session.set_bias(true).is_err(), fail_on);
            if fail_on {
                assert_eq!(*mock.calls.borrow(), ["ON", "OFF"]);
            }
            drop(session);
            assert_eq!(*mock.calls.borrow(), ["ON", "OFF"]);
        }
    }

    #[test]
    fn failed_on_and_failed_rollback_leave_cleanup_armed() {
        let mock = Mock {
            fail_on: true,
            off_failures: Cell::new(2),
            ..Mock::default()
        };
        let mut session = Session::new(&mock, None);
        let error = session.set_bias(true).expect_err("unconfirmed");
        assert!(error.to_string().contains("OFF unconfirmed"));
        drop(session);
        assert_eq!(*mock.calls.borrow(), ["ON", "OFF", "OFF", "OFF"]);
    }

    #[test]
    fn cleanup_reports_both_errors_and_still_releases_the_receiver() {
        let mock = Mock {
            fail_rx: true,
            off_failures: Cell::new(4),
            ..Mock::default()
        };
        let mut session = Session::new(&mock, None);
        session.set_bias(true).expect("ON");
        let error = session.shutdown().expect_err("unconfirmed").to_string();
        assert!(error.contains("OFF unconfirmed") && error.contains(STOP_FAILED));
        assert!(
            mock.calls
                .borrow()
                .starts_with(&["ON", "OFF", "OFF", "stop"])
        );
    }

    #[test]
    fn named_open_never_falls_back_to_first_available() {
        let mock = Mock::default();
        let asked = RefCell::new(Vec::new());
        let only_first = |selected: Option<NonZeroU64>| {
            asked.borrow_mut().push(selected);
            match selected {
                None => Ok(&mock),
                Some(_) => Err(super::SourceError::OpenFailed("ambiguous".into())),
            }
        };
        assert!(Session::open(Some(unit(42)), only_first).is_err());
        // Zero is a wildcard on some driver paths. The serial's type keeps
        // it from the opener: `parse_device_serial` is where it is refused.
        assert_eq!(*asked.borrow(), [Some(unit(42))]);
        assert!(mock.calls.borrow().is_empty());
        let session = Session::open(None, only_first).expect("explicit wildcard");
        assert!(session.serial.is_none());
    }

    #[test]
    fn startup_and_cleanup_errors_remain_distinguishable() {
        for failure in ["configure", ON_FAILED, "RX failed"] {
            let mock = Mock {
                fail_on: failure == ON_FAILED,
                fail_rx: true,
                ..Mock::default()
            };
            let result = Session::new(&mock, Some(unit(42))).start(
                true,
                |_| {
                    if failure == "configure" {
                        Err(super::SourceError::TuneFailed("configure".into()))
                    } else {
                        Ok(2_500_000)
                    }
                },
                |_, _| {
                    if failure == "RX failed" {
                        Err(super::SourceError::OpenFailed("RX failed".into()))
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(
                matches!(result,
                    Err(super::SourceError::StartCleanupFailed {start, cleanup})
                    if start.contains(failure) && cleanup.contains(STOP_FAILED)
                ),
                "expected a distinct release error for {failure}"
            );
            assert!(mock.calls.borrow().contains(&"stop"));
        }
    }

    #[test]
    fn pre_rx_errors_clean_up_the_claimed_handle() {
        for fail_config in [false, true] {
            let mock = Mock::default();
            let session = Session::open(Some(unit(42)), |selected| {
                assert_eq!(selected, Some(unit(42)));
                Ok(&mock)
            })
            .expect("verified");
            let result = session.start(
                true,
                |device| {
                    device.calls.borrow_mut().push("configure");
                    if fail_config {
                        return Err(super::SourceError::TuneFailed("gain".into()));
                    }
                    Ok(2_500_000)
                },
                |device, _| {
                    device.calls.borrow_mut().push("start");
                    Err::<(), _>(super::SourceError::OpenFailed("RX failed".into()))
                },
            );
            assert!(result.is_err());
            if fail_config {
                assert_eq!(*mock.calls.borrow(), ["configure", "OFF", "stop"]);
            } else {
                assert_eq!(*mock.calls.borrow(), ["configure", "OFF", "start", "stop"]);
            }
        }
    }
}

#[test]
fn converter_recovery_and_both_signs_reach_the_same_hardware_target() {
    let mut source = AirspySource::new();
    source.tune(100_000_000.0).expect("idle tune");
    assert!(source.set_converter_offset(-120_000_000.0).is_err());
    for (rf, offset) in [
        (4_235_000.0, 120_000_000.0),
        (224_235_000.0, -100_000_000.0),
    ] {
        source.tune(rf).expect("RF tune");
        source.set_converter_offset(offset).expect("valid offset");
        assert_eq!(
            source.hardware_freq_hz(source.frequency).expect("target"),
            124_235_000
        );
    }
}
