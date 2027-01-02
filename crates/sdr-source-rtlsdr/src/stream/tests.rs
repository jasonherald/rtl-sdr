use super::*;
use librtlsdr_rs::RtlSdrError;
use sdr_types::Complex;
use std::sync::mpsc;
use std::time::Instant;

const WAIT_LIMIT: Duration = Duration::from_secs(5);
const OLD: u8 = 42;
const NEW: u8 = 200;
const SLOT_BYTES: usize = 8;

fn fixture(slots: usize) -> (RtlSdrSource, Arc<UsbRingBuffer>) {
    let mut source = RtlSdrSource::new(0);
    let ring = Arc::new(UsbRingBuffer::new(slots, SLOT_BYTES));
    source.ring = Some(Arc::clone(&ring));
    (source, ring)
}

fn read(source: &mut RtlSdrSource, samples: usize) -> usize {
    let mut out = [Complex::default(); SLOT_BYTES];
    source
        .read_samples(&mut out[..samples], std::time::Duration::ZERO)
        .expect("read ring")
        .sample_count()
}

#[test]
fn retries_split_at_delivery_and_only_on_the_first_nonempty_read() {
    let (mut source, ring) = fixture(4);
    let running = AtomicBool::new(true);
    let mut transfers = [
        Ok(SLOT_BYTES),
        Err(RtlSdrError::Usb(rusb::Error::Timeout)),
        Ok(0),
        Ok(1),
        Ok(SLOT_BYTES),
        Ok(SLOT_BYTES),
        Ok(5),
    ]
    .into_iter();
    run_reader_thread(
        |_| {
            let result = transfers.next().expect("scripted read");
            if transfers.len() == 0 {
                running.store(false, Ordering::Release);
            }
            result
        },
        &ring,
        &running,
        || running.store(false, Ordering::Release),
    );
    assert_eq!(transfers.len(), 0, "unexpected backpressure");
    assert_eq!(source.read_segment(), Some(0));
    assert_eq!(read(&mut source, 2), 2);
    assert_eq!(read(&mut source, 8), 2);
    assert_eq!(read(&mut source, 0), 0);
    assert_eq!(source.read_segment(), Some(0));
    assert_eq!(read(&mut source, 1), 1);
    assert_eq!(source.read_segment(), Some(1));
    assert_eq!(read(&mut source, 8), 3);
    assert_eq!(read(&mut source, 8), 4);
    assert_eq!(source.read_segment(), Some(1));
    assert_eq!(read(&mut source, 8), 2);
    assert_eq!(source.read_segment(), Some(2));
    assert_eq!(read(&mut source, 8), 0);
    assert_eq!(source.read_segment(), Some(2));
    assert!(source.iq_loss().is_none());
}

#[test]
fn full_queue_marks_the_next_transfer_after_the_buffered_backlog() {
    let (mut source, ring) = fixture(2);
    let running = AtomicBool::new(true);
    let mut transfers = 0;
    run_reader_thread(
        |_| {
            transfers += 1;
            if transfers == 3 {
                running.store(false, Ordering::Release);
            }
            Ok(SLOT_BYTES)
        },
        &ring,
        &running,
        || {
            assert_eq!(read(&mut source, 8), 4);
            assert_eq!(source.read_segment(), Some(0));
        },
    );
    assert_eq!(read(&mut source, 8), 4);
    assert_eq!(source.read_segment(), Some(0));
    assert_eq!(read(&mut source, 8), 4);
    assert_eq!(source.read_segment(), Some(1));
}

fn fill_new(buf: &mut [u8]) -> Result<usize, RtlSdrError> {
    buf.get_mut(..SLOT_BYTES)
        .ok_or(RtlSdrError::Usb(rusb::Error::Overflow))?
        .fill(NEW);
    Ok(SLOT_BYTES)
}

fn expect_new(source: &mut RtlSdrSource) {
    let mut samples = [Complex::default(); 4];
    assert_eq!(
        source
            .read_samples(&mut samples, WAIT_LIMIT)
            .expect("fresh stream")
            .sample_count(),
        samples.len()
    );
    assert!(samples.iter().all(|s| s.re > 0.0 && s.im > 0.0));
}

#[test]
fn restart_joins_inflight_read_and_discards_queued_and_partial_slots() {
    let mut source = RtlSdrSource::new(0);
    let (tx, rx) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let mut calls = 0;
    source
        .start_reader(move |buf| {
            calls += 1;
            if calls == 3 {
                tx.send(()).expect("signal in-flight transfer");
                wait.recv_timeout(WAIT_LIMIT)
                    .expect("release in-flight transfer");
            }
            buf[..SLOT_BYTES].fill(OLD);
            Ok(SLOT_BYTES)
        })
        .expect("old reader");
    rx.recv_timeout(WAIT_LIMIT).expect("two queued slots");
    assert_eq!(read(&mut source, 1), 1);
    let previous = source.read_segment();
    let cancelled = Arc::clone(&source.running);
    let unblock = std::thread::spawn(move || {
        let until = Instant::now() + WAIT_LIMIT;
        while cancelled.load(Ordering::Acquire) {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        release.send(()).expect("release read");
    });
    source
        .restart_for_tune(
            |s| {
                assert!(s.ring.is_none() && s.reader_thread.is_none());
                Ok(())
            },
            |s| {
                assert!(s.ring.is_none());
                Ok(fill_new)
            },
            RtlSdrSource::start_reader,
        )
        .expect("fresh tune");
    unblock.join().expect("transfer finished");
    assert_ne!(source.read_segment(), previous);
    expect_new(&mut source);
    source.stop().expect("stop");
    assert!(source.read_segment().is_none());
}

#[test]
fn recovered_tune_rejects_the_request_and_resumes_on_a_fresh_ring() {
    let mut source = RtlSdrSource::new(0);
    source.start_reader(fill_new).expect("old reader");
    let baseline = source.read_segment();
    let error = source.restart_for_tune(
        |_| Err(SourceError::TuneFailed("previous center restored".into())),
        |_| Ok(fill_new),
        RtlSdrSource::start_reader,
    );
    assert!(matches!(error, Err(SourceError::TuneFailed(_))));
    assert_ne!(source.read_segment(), baseline);
    expect_new(&mut source);
}

#[test]
fn failed_restore_or_endpoint_reset_cannot_replay_the_retired_queue() {
    for failed_restore in [true, false] {
        let mut source = RtlSdrSource::new(0);
        source.start_reader(fill_new).expect("old reader");
        let result = source.restart_for_tune(
            |_| {
                if failed_restore {
                    Err(SourceError::TuneRestoreFailed {
                        tune: "write".into(),
                        restore: "reset".into(),
                    })
                } else {
                    Ok(())
                }
            },
            |_| {
                assert!(!failed_restore, "a lost tune cannot restart the reader");
                Err::<fn(&mut [u8]) -> Result<usize, RtlSdrError>, _>(SourceError::OpenFailed(
                    "USB reset".into(),
                ))
            },
            RtlSdrSource::start_reader,
        );
        if failed_restore {
            assert!(matches!(result, Err(SourceError::TuneRestoreFailed { .. })));
        } else {
            assert!(
                matches!(&result, Err(SourceError::ReadFailed(cause))
                    if cause == "RTL-SDR stream did not restart (USB reset)"),
                "{result:?}"
            );
        }
        assert_retired(&mut source);
    }
}

/// A reset of an unplugged receiver fails too, and its error would hide
/// that the connection is lost.
#[test]
fn unplugged_tune_ends_the_restart_with_its_own_error() {
    const CAUSE: &str = "device lost";
    let mut source = RtlSdrSource::new(0);
    source.start_reader(fill_new).expect("old reader");
    let mut after = Vec::new();
    let mut started = false;
    let result = source.restart_for_tune(
        |_| {
            Err(SourceError::Disconnected {
                cause: CAUSE.into(),
            })
        },
        |_| {
            after.push("reset");
            Err::<(), _>(SourceError::ReadFailed("USB reset".into()))
        },
        |_, ()| {
            started = true;
            Ok(())
        },
    );
    assert!(
        matches!(&result, Err(SourceError::Disconnected { cause }) if cause == CAUSE),
        "{result:?}"
    );
    assert!(after.is_empty() && !started);
    assert_retired(&mut source);
}

#[test]
fn offline_fresh_tune_cannot_be_deferred_until_play() {
    let mut source = RtlSdrSource::new(0);
    let prior = source.frequency;
    assert!(matches!(
        source.tune_fresh(137_100_000.0),
        Err(SourceError::NotRunning)
    ));
    assert_eq!(source.frequency.to_bits(), prior.to_bits());
    assert!(source.read_segment().is_none());
}

#[test]
fn fatal_bulk_read_cannot_be_revived_by_a_new_tune() {
    let mut source = RtlSdrSource::new(0);
    let (tx, rx) = mpsc::channel();
    source
        .start_reader(move |_| {
            tx.send(()).expect("reader active");
            Err(RtlSdrError::DeviceLost)
        })
        .expect("reader");
    rx.recv_timeout(WAIT_LIMIT).expect("fatal read");
    let mut tuned = false;
    let result = source.restart_for_tune(
        |_| {
            tuned = true;
            Ok(())
        },
        |_| Ok(fill_new),
        RtlSdrSource::start_reader,
    );
    assert!(
        matches!(&result, Err(SourceError::Disconnected { cause })
            if cause == "USB reader error: device lost"),
        "{result:?}"
    );
    assert!(!tuned);
    assert_retired(&mut source);
}

/// What a reader reports when each of its reads returns `error`: to a
/// read, and to a tune that finds it dead.
fn reports_of(error: fn() -> RtlSdrError) -> [SourceError; 2] {
    let mut source = RtlSdrSource::new(0);
    source.start_reader(move |_| Err(error())).expect("reader");
    let read = source
        .read_samples(&mut [Complex::default()], WAIT_LIMIT)
        .expect_err("the reader died");
    let tune = source
        .restart_for_tune(|_| Ok(()), |_| Ok(fill_new), RtlSdrSource::start_reader)
        .expect_err("the reader died");
    [read, tune]
}

/// The reader knows why it stopped, and says so. The connection is lost
/// for the errors that the driver counts as a disconnect: on Linux an
/// unplugged dongle can end the read in flight with an I/O error.
#[test]
fn dead_reader_reports_the_cause_that_ended_it() {
    const CAUSE: &str = "USB reader error: USB error: Overflow";
    for error in reports_of(|| RtlSdrError::Usb(rusb::Error::Overflow)) {
        assert!(
            matches!(&error, SourceError::ReadFailed(why) if why == CAUSE),
            "{error}"
        );
    }
    for error in reports_of(|| RtlSdrError::Usb(rusb::Error::Io)) {
        assert!(
            matches!(&error, SourceError::Disconnected { cause } if cause.contains("Input/Output")),
            "{error}"
        );
    }
}

#[test]
fn drop_joins_a_reader_waiting_on_a_full_ring() {
    let mut source = RtlSdrSource::new(0);
    let (tx, rx) = mpsc::channel();
    let mut remaining = RING_SLOTS;
    source
        .start_reader(move |buf| {
            remaining -= 1;
            if remaining == 0 {
                tx.send(()).expect("ring filled");
            }
            fill_new(buf)
        })
        .expect("reader");
    rx.recv_timeout(WAIT_LIMIT).expect("reached last slot");
    drop(source);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

fn assert_retired(source: &mut RtlSdrSource) {
    assert!(source.reader_thread.is_none());
    assert!(!source.running.load(Ordering::Acquire));
    assert!(source.read_segment().is_none());
    assert!(matches!(
        source.read_samples(&mut [Complex::default(); 1], std::time::Duration::ZERO),
        Err(SourceError::NotRunning)
    ));
}

#[test]
#[allow(
    clippy::panic,
    reason = "simulate a panicking USB worker to exercise join failure"
)]
fn failed_join_retires_unread_samples_before_the_tuner_can_run() {
    let mut source = RtlSdrSource::new(0);
    let (tx, rx) = mpsc::channel();
    let mut queued = false;
    source
        .start_reader(move |buf| {
            if queued {
                tx.send(()).expect("second transfer");
                panic!("simulated USB worker panic");
            }
            queued = true;
            fill_new(buf)
        })
        .expect("reader");
    rx.recv_timeout(WAIT_LIMIT).expect("unread first transfer");
    let mut tuned = false;
    let result = source.restart_for_tune(
        |_| {
            tuned = true;
            Ok(())
        },
        |_| Ok(fill_new),
        RtlSdrSource::start_reader,
    );
    assert!(
        matches!(result, Err(SourceError::ReadFailed(message)) if message.contains("panicked"))
    );
    assert!(!tuned);
    assert_retired(&mut source);
}

#[test]
fn failed_reader_start_after_reset_keeps_the_old_partial_slot_retired() {
    let mut source = RtlSdrSource::new(0);
    source.start_reader(fill_new).expect("reader");
    let until = Instant::now() + WAIT_LIMIT;
    while read(&mut source, 1) == 0 {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    let result = source.restart_for_tune(
        |_| Ok(()),
        |_| Ok(fill_new),
        |s, _| {
            assert_retired(s);
            Err(SourceError::OpenFailed("reader spawn failed".into()))
        },
    );
    assert!(
        matches!(result, Err(SourceError::ReadFailed(message)) if message.contains("reader spawn failed"))
    );
    assert_retired(&mut source);
}

#[test]
fn usb_read_waits_for_data_and_wakes_on_unplug() {
    use sdr_pipeline::read_contract::{during_wait, idle_read_waits};
    use sdr_pipeline::source_manager::ReadOutcome as SourceRead;

    let mut source = RtlSdrSource::new(0);
    let (tx, rx) = mpsc::channel();
    source
        .start_reader(move |buf| {
            rx.recv_timeout(WAIT_LIMIT)
                .map_err(|_| RtlSdrError::Usb(rusb::Error::NoDevice))?;
            buf[..2].copy_from_slice(&[OLD, NEW]);
            Ok(2)
        })
        .expect("start");
    idle_read_waits(&mut source);
    let result = during_wait(&mut source, || tx.send(()).expect("USB transfer"));
    assert_eq!(result.expect("slot"), SourceRead::from_count(1));
    let error = during_wait(&mut source, move || drop(tx)).expect_err("unplugged");
    assert!(
        matches!(&error, SourceError::Disconnected { cause }
            if cause == "USB reader error: USB error: No such device (it may have been disconnected)"),
        "{error}"
    );
    source.stop_reader().expect("join");
}

mod gap_lines;
