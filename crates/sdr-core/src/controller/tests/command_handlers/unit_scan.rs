//! The Airspy unit scan runs on a thread of its own, with a lister that
//! each test supplies. No test scans the USB bus.

use super::*;
use crate::controller::unit_scan::{ScanResult, UnitScan};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// How long a test waits for an answer that must come.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a gated lister waits for the test before it gives up. Only a
/// scan that runs on the caller's thread ever waits this long.
const GATE_TIMEOUT: Duration = Duration::from_secs(2);
const UNIT: u64 = 0x0123_4567_89AB_CDEF;
const OTHER_UNIT: u64 = 0x0000_0000_0000_0007;

/// What a gated lister saw.
#[derive(Default)]
struct Probe {
    runs: AtomicUsize,
    thread: Mutex<Option<std::thread::ThreadId>>,
}

/// A scan whose lister waits until the test sends on the returned channel.
fn gated(result: ScanResult) -> (UnitScan, Arc<Probe>, mpsc::Sender<()>) {
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let probe = Arc::new(Probe::default());
    let seen = Arc::clone(&probe);
    let scan = UnitScan::new(Arc::new(move || {
        seen.runs.fetch_add(1, Ordering::SeqCst);
        *seen.thread.lock().unwrap() = Some(std::thread::current().id());
        let _ = wait.lock().unwrap().recv_timeout(GATE_TIMEOUT);
        result.clone()
    }));
    (scan, probe, release)
}

fn listed(rx: &mpsc::Receiver<DspToUi>) -> Option<ScanResult> {
    rx.try_iter().find_map(|msg| match msg {
        DspToUi::AirspyDeviceList(scan) => Some(scan),
        _ => None,
    })
}

/// Wait for the scan thread's answer.
fn answer(rx: &mpsc::Receiver<DspToUi>) -> ScanResult {
    loop {
        let message = rx
            .recv_timeout(ANSWER_TIMEOUT)
            .expect("a unit list arrives");
        if let DspToUi::AirspyDeviceList(scan) = message {
            return scan;
        }
    }
}

/// The scan opens every Airspy on the bus, with a timeout of a second a
/// request (#1099). The DSP thread must go on with its commands meanwhile.
#[test]
fn airspy_unit_scan_does_not_run_on_the_dsp_thread() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let (scan, probe, release) = gated(Ok(vec![UNIT]));
    state.unit_scan = scan;
    handle_command(&mut state, &tx, UiToDsp::RefreshAirspyDevices);
    // The lister still waits, and the next command is handled.
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetAirspyUnit(crate::messages::AirspyUnit::Serial(UNIT)),
    );
    assert_eq!(state.airspy_unit, crate::messages::AirspyUnit::Serial(UNIT));
    assert_eq!(listed(&rx), None, "the list arrived before the scan ended");

    release.send(()).unwrap();
    assert_eq!(answer(&rx), Ok(vec![UNIT]));
    let scanned_on = probe.thread.lock().unwrap().expect("the lister ran");
    assert_ne!(scanned_on, std::thread::current().id());
}

#[test]
fn airspy_unit_scan_reports_the_injected_result() {
    let results: [ScanResult; 3] = [
        Ok(vec![]),
        Ok(vec![UNIT, OTHER_UNIT]),
        Err("No permission to open the Airspy. Check its udev rule".to_owned()),
    ];
    for result in results {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        let listed = result.clone();
        state.unit_scan = UnitScan::new(Arc::new(move || listed.clone()));
        handle_command(&mut state, &tx, UiToDsp::RefreshAirspyDevices);
        assert_eq!(answer(&rx), result);
    }
}

/// A request during a running scan starts no second one: the answer of
/// the running scan serves both. After the answer a request scans again.
#[test]
fn two_refresh_requests_in_quick_succession_run_one_scan() {
    let (tx, rx) = mpsc::channel();
    let (scan, probe, release) = gated(Ok(vec![UNIT]));
    assert!(scan.request(&tx), "the first request starts a scan");
    assert!(!scan.request(&tx), "the second one joins it");
    release.send(()).unwrap();
    assert_eq!(answer(&rx), Ok(vec![UNIT]));
    assert_eq!(probe.runs.load(Ordering::SeqCst), 1);
    assert_eq!(listed(&rx), None, "one scan gives one answer");

    assert!(scan.request(&tx), "a request after the answer scans again");
    release.send(()).unwrap();
    assert_eq!(answer(&rx), Ok(vec![UNIT]));
    assert_eq!(probe.runs.load(Ordering::SeqCst), 2);
}

/// The UI rebuilds its unit list on every answer, so a scan that dies
/// must still answer, and it must not block the next request.
#[test]
fn a_scan_that_panics_still_answers_and_allows_the_next_scan() {
    let (tx, rx) = mpsc::channel();
    let runs = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&runs);
    let scan = UnitScan::new(Arc::new(move || {
        assert!(
            seen.fetch_add(1, Ordering::SeqCst) > 0,
            "the first scan dies"
        );
        Ok(vec![UNIT])
    }));
    assert!(scan.request(&tx));
    assert_eq!(
        answer(&rx),
        Err("The Airspy unit scan did not finish".to_owned())
    );
    assert!(scan.request(&tx));
    assert_eq!(answer(&rx), Ok(vec![UNIT]));
}

/// Only the engine's own thread installs the scan of the real USB bus. A
/// controller state that a test builds has none, and says so.
#[test]
fn a_controller_state_without_an_engine_scans_no_usb_bus() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    handle_command(&mut state, &tx, UiToDsp::RefreshAirspyDevices);
    assert_eq!(
        answer(&rx),
        Err("The Airspy unit scan is not available".to_owned())
    );
}
