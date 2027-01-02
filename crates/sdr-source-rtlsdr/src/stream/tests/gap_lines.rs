//! The log lines of breaks in the stream.
use super::*;
use sdr_types::diag;
use sdr_types::log_capture::{LogLine, capture};

type Transfer = Result<usize, RtlSdrError>;

/// What the reader logs about its stream for these transfers.
fn lines(filter: &str, transfers: Vec<Transfer>) -> Vec<LogLine> {
    let (_source, ring) = fixture(transfers.len());
    let running = AtomicBool::new(true);
    let mut transfers = transfers.into_iter();
    let read = |_: &mut [u8]| {
        let result = transfers.next().expect("scripted read");
        running.store(transfers.len() > 0, Ordering::Release);
        result
    };
    let run = || run_reader_thread(read, &ring, &running, || unreachable!("the ring has room"));
    let mut lines = capture(filter, run).1;
    lines.retain(|line| line.target == diag::SOURCE);
    lines
}

const DIAGNOSTIC: &str = "info,diag=debug";
const DATA: Transfer = Ok(SLOT_BYTES);
const TIMEOUT: Transfer = Err(RtlSdrError::Usb(rusb::Error::Timeout));

#[test]
fn an_unbroken_stream_has_no_line() {
    assert_eq!(lines(DIAGNOSTIC, vec![DATA, DATA, DATA]), []);
}

#[test]
fn a_gap_has_one_line_with_its_first_cause() {
    let rows = [
        (vec![DATA, TIMEOUT, Ok(0), DATA, DATA], "read_timeout", "2"),
        (vec![DATA, Ok(0), DATA], "empty_read", "1"),
        (vec![DATA, Ok(5)], "odd_transfer", "0"),
    ];
    for (transfers, reason, failed) in rows {
        let lines = lines(DIAGNOSTIC, transfers);
        assert_eq!(lines.len(), 1, "{reason}: {lines:?}");
        assert_eq!(lines[0].message, "USB stream gap");
        assert_eq!(lines[0].level, tracing::Level::DEBUG);
        assert_eq!(lines[0].field("reason"), Some(reason));
        assert_eq!(lines[0].field("failed_reads"), Some(failed));
        assert_eq!(lines[0].field("suppressed"), Some("0"));
        assert!(lines[0].field("gap_ms").is_some());
    }
}

#[test]
fn a_full_ring_is_a_gap_of_its_own_kind() {
    let (mut source, ring) = fixture(1);
    let running = AtomicBool::new(true);
    let mut transfers = 0;
    let fill = |_: &mut [u8]| {
        transfers += 1;
        running.store(transfers < 2, Ordering::Release);
        DATA
    };
    let run = || {
        run_reader_thread(fill, &ring, &running, || {
            read(&mut source, SLOT_BYTES);
        });
    };
    let mut lines = capture(DIAGNOSTIC, run).1;
    lines.retain(|line| line.target == diag::SOURCE);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].field("reason"), Some("ring_full"));
}

/// A bad cable can break the stream many times in a second.
#[test]
fn many_gaps_together_have_one_line() {
    let transfers = (0..50).flat_map(|_| [TIMEOUT, DATA]).collect();
    assert_eq!(lines(DIAGNOSTIC, transfers).len(), 1);
}

#[test]
fn at_info_a_gap_has_no_line() {
    assert_eq!(lines("info", vec![DATA, TIMEOUT, DATA]), []);
}
