//! The Airspy unit scan runs on a thread of its own, with a lister that
//! each test supplies. No test scans the USB bus.

use super::*;
use crate::controller::unit_scan::{ScanResult, UnitScan};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How long a test waits for an answer that must come.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a gated lister waits for the test before it gives up. Only a
/// scan that runs on the caller's thread ever waits this long.
const GATE_TIMEOUT: Duration = Duration::from_secs(2);
const UNIT: u64 = 0x0123_4567_89AB_CDEF;
const OTHER_UNIT: u64 = 0x0000_0000_0000_0007;
/// Requests that arrive while one scan runs.
const REQUESTS_DURING_A_SCAN: usize = 3;
/// Scans whose answers the order test compares.
const ORDERED_SCANS: usize = 200;

/// What a gated lister finds and what it saw.
struct Probe {
    /// What is on the bus. A scan reads it when it starts.
    bus: Mutex<ScanResult>,
    /// Scans that have read the bus.
    runs: AtomicUsize,
    thread: Mutex<Option<std::thread::ThreadId>>,
}

impl Probe {
    /// Wait until this many scans have read the bus.
    fn started(&self, scans: usize) {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        while self.runs.load(Ordering::SeqCst) < scans {
            assert!(Instant::now() < deadline, "scan {scans} did not start");
            std::thread::yield_now();
        }
    }
}

/// A scan whose lister reads the bus at once and then waits until the
/// test sends on the returned channel. Each send lets one scan end.
fn gated(bus: ScanResult) -> (UnitScan, Arc<Probe>, mpsc::Sender<()>) {
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let probe = Arc::new(Probe {
        bus: Mutex::new(bus),
        runs: AtomicUsize::new(0),
        thread: Mutex::new(None),
    });
    let seen = Arc::clone(&probe);
    let scan = UnitScan::new(Arc::new(move || {
        let found = seen.bus.lock().unwrap().clone();
        *seen.thread.lock().unwrap() = Some(std::thread::current().id());
        seen.runs.fetch_add(1, Ordering::SeqCst);
        let _ = wait.lock().unwrap().recv_timeout(GATE_TIMEOUT);
        found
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
    state.airspy.unit_scan = scan;
    handle_command(&mut state, &tx, UiToDsp::RefreshAirspyDevices);
    // The lister still waits, and the next command is handled.
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetAirspyUnit(crate::messages::AirspyUnit::Serial(airspy_serial(UNIT))),
    );
    assert_eq!(
        state.airspy.unit,
        crate::messages::AirspyUnit::Serial(airspy_serial(UNIT))
    );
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
        state.airspy.unit_scan = UnitScan::new(Arc::new(move || listed.clone()));
        handle_command(&mut state, &tx, UiToDsp::RefreshAirspyDevices);
        assert_eq!(answer(&rx), result);
    }
}

/// A scan that already runs may have read the bus before a request
/// arrived, so its answer cannot serve that request. Its thread scans once
/// more, and that scan finds the unit that was plugged in meanwhile.
#[test]
fn a_request_during_a_scan_is_answered_by_a_scan_that_starts_after_it() {
    let (tx, rx) = mpsc::channel();
    let (scan, probe, release) = gated(Ok(vec![UNIT]));
    assert!(scan.request(&tx), "the first request starts a scan");
    probe.started(1);
    *probe.bus.lock().unwrap() = Ok(vec![UNIT, OTHER_UNIT]);
    assert!(!scan.request(&tx), "the second one starts no second thread");

    release.send(()).unwrap();
    assert_eq!(answer(&rx), Ok(vec![UNIT]), "the scan that ran already");
    release.send(()).unwrap();
    assert_eq!(
        answer(&rx),
        Ok(vec![UNIT, OTHER_UNIT]),
        "the scan that started after the request"
    );
    assert_eq!(probe.runs.load(Ordering::SeqCst), 2);
}

/// However many requests arrive during one scan, one more scan serves
/// them all. The thread then ends, and the next request starts a new one.
#[test]
fn requests_during_a_scan_add_one_scan_however_many_they_are() {
    let (tx, rx) = mpsc::channel();
    let (scan, probe, release) = gated(Ok(vec![UNIT]));
    assert!(scan.request(&tx), "the first request starts a scan");
    for _ in 0..REQUESTS_DURING_A_SCAN {
        assert!(!scan.request(&tx), "a scan runs already");
    }
    for _ in 0..2 {
        release.send(()).unwrap();
        assert_eq!(answer(&rx), Ok(vec![UNIT]));
    }
    assert_eq!(listed(&rx), None, "two scans give two answers");

    assert!(scan.request(&tx), "no scan runs after the second answer");
    release.send(()).unwrap();
    assert_eq!(answer(&rx), Ok(vec![UNIT]));
    assert_eq!(probe.runs.load(Ordering::SeqCst), 3);
}

/// The UI shows the last answer it received, so an older scan's answer
/// must never come after a newer one's. Here each scan lists its own
/// number in place of a serial. Some requests find a scan running and
/// some find none, so both a second scan on one thread and a new thread
/// after an ended one are among them.
#[test]
fn answers_arrive_in_the_order_in_which_their_scans_started() {
    let (tx, rx) = mpsc::channel();
    let started = AtomicU64::new(0);
    let scan = UnitScan::new(Arc::new(move || {
        Ok(vec![started.fetch_add(1, Ordering::SeqCst)])
    }));
    let mut order = Vec::new();
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    while order.len() < ORDERED_SCANS {
        assert!(Instant::now() < deadline, "the scans stopped answering");
        scan.request(&tx);
        order.extend(rx.try_iter().filter_map(|message| match message {
            DspToUi::AirspyDeviceList(Ok(units)) => units.first().copied(),
            _ => None,
        }));
    }
    assert!(
        order.windows(2).all(|pair| pair[0] < pair[1]),
        "an answer came after a newer one: {order:?}"
    );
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

/// A request during a scan that then dies has its answer as well: the scan
/// did not finish. The dead thread's note to scan once more dies with it,
/// so the next request runs one scan and not two.
#[test]
fn a_request_during_a_scan_that_dies_adds_no_scan_to_the_next_request() {
    let (tx, rx) = mpsc::channel();
    let (release, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let scans = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&scans);
    let scan = UnitScan::new(Arc::new(move || {
        let earlier = seen.fetch_add(1, Ordering::SeqCst);
        let _ = wait.lock().unwrap().recv_timeout(GATE_TIMEOUT);
        assert!(earlier > 0, "the first scan dies");
        Ok(vec![UNIT])
    }));
    assert!(scan.request(&tx), "the first request starts a scan");
    assert!(!scan.request(&tx), "a scan runs already");
    release.send(()).unwrap();
    assert_eq!(
        answer(&rx),
        Err("The Airspy unit scan did not finish".to_owned())
    );

    assert!(
        scan.request(&tx),
        "the dead thread does not count as running"
    );
    release.send(()).unwrap();
    assert_eq!(answer(&rx), Ok(vec![UNIT]));
    assert!(scan.request(&tx), "that thread ended after its one scan");
    release.send(()).unwrap();
    assert_eq!(answer(&rx), Ok(vec![UNIT]));
    assert_eq!(scans.load(Ordering::SeqCst), 3);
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
