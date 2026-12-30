//! The scan for connected Airspy units, on a thread of its own.
//!
//! The scan opens every Airspy on the bus and reads its USB descriptors,
//! each request with a timeout of a second. The DSP thread reads no IQ
//! while it waits, and the receiver's block queue holds a tenth of a
//! second at the highest rate. The controller does not use the list: it
//! starts the scan, and the scan's thread sends the answer.
//!
//! Two rules hold for the answers. A request is followed by the answer of
//! a scan that started after it: a scan that already runs may have read
//! the bus before the request, so its thread scans once more. And answers
//! arrive in the order in which their scans started, because the UI shows
//! the last one it received.

use super::{DspToUi, mpsc};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The serials of the connected units, or why they could not be listed.
pub(super) type ScanResult = Result<Vec<u64>, String>;

/// Lists the connected units. The engine's lister scans the USB bus.
pub(super) type Lister = Arc<dyn Fn() -> ScanResult + Send + Sync>;

const THREAD_NAME: &str = "airspy-unit-scan";
const NOT_AVAILABLE: &str = "The Airspy unit scan is not available";
const DID_NOT_FINISH: &str = "The Airspy unit scan did not finish";

/// What the controller and the scan thread both read and write.
#[derive(Default)]
struct Progress {
    /// A scan thread runs. A request then starts no second one.
    running: bool,
    /// A request arrived while the thread ran. The thread scans once more
    /// before it ends, however many such requests there were.
    again: bool,
}

/// Either flag is valid alone, so a poisoned lock is still usable.
fn locked(progress: &Mutex<Progress>) -> MutexGuard<'_, Progress> {
    progress.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct UnitScan {
    lister: Lister,
    progress: Arc<Mutex<Progress>>,
}

impl UnitScan {
    pub fn new(lister: Lister) -> Self {
        Self {
            lister,
            progress: Arc::default(),
        }
    }

    /// The scan of this machine's USB bus. Only the engine's thread
    /// installs it, so no test reaches the hardware.
    pub fn connected() -> Self {
        Self::new(Arc::new(|| {
            sdr_source_airspy::list_device_serials().map_err(|error| error.to_string())
        }))
    }

    /// For a controller state that no engine drives.
    pub fn unavailable() -> Self {
        Self::new(Arc::new(|| Err(NOT_AVAILABLE.to_owned())))
    }

    /// Start a scan thread unless one runs already. The thread sends
    /// `DspToUi::AirspyDeviceList` after each scan. Returns `false` for a
    /// request during a running scan: no second thread starts, and the
    /// running one scans once more.
    pub fn request(&self, tx: &mpsc::Sender<DspToUi>) -> bool {
        let Some(run) = self.begin(tx) else {
            return false;
        };
        let lister = Arc::clone(&self.lister);
        let spawned = std::thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || run.scan(&lister));
        if let Err(error) = spawned {
            // The thread's closure was dropped, and its run with it.
            tracing::warn!(%error, "Airspy unit scan thread did not start");
        }
        true
    }

    /// Claim the scan for a new thread, or ask the running one to scan
    /// once more.
    fn begin(&self, tx: &mpsc::Sender<DspToUi>) -> Option<Run> {
        let mut progress = locked(&self.progress);
        if progress.running {
            progress.again = true;
            return None;
        }
        progress.running = true;
        Some(Run {
            progress: Arc::clone(&self.progress),
            tx: tx.clone(),
            ended: false,
        })
    }
}

/// One scan thread's work. A run that is dropped before it ended answers
/// that the scan did not finish: its lister panicked, or its thread could
/// not start. The UI rebuilds its unit list on every answer, and the next
/// request must be free to scan.
struct Run {
    progress: Arc<Mutex<Progress>>,
    tx: mpsc::Sender<DspToUi>,
    ended: bool,
}

impl Run {
    /// Scan, answer, and scan once more for each time a request arrived
    /// meanwhile.
    ///
    /// The answer is sent under the lock that also ends the run. A request
    /// waits for that lock, so a later thread cannot answer before this
    /// one has.
    fn scan(mut self, lister: &Lister) {
        loop {
            let result = lister();
            let mut progress = locked(&self.progress);
            let _ = self.tx.send(DspToUi::AirspyDeviceList(result));
            if !std::mem::take(&mut progress.again) {
                progress.running = false;
                self.ended = true;
                return;
            }
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        let mut progress = locked(&self.progress);
        let _ = self
            .tx
            .send(DspToUi::AirspyDeviceList(Err(DID_NOT_FINISH.to_owned())));
        // A request that arrived meanwhile has this answer. The next one
        // starts a new thread.
        *progress = Progress::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const UNIT: u64 = 0x0123_4567_89AB_CDEF;
    /// How long the test waits for an answer that must come.
    const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

    /// The system can refuse a new thread. The standard library then drops
    /// the thread's closure, and the run in it. No test can make the system
    /// refuse, so this one drops a run that never scanned, as the refusal
    /// does.
    #[test]
    fn a_run_that_never_scanned_answers_and_frees_the_next_request() {
        let (tx, rx) = mpsc::channel();
        let scan = UnitScan::new(Arc::new(|| Ok(vec![UNIT])));
        drop(scan.begin(&tx).expect("no scan runs yet"));
        assert!(matches!(
            rx.try_recv(),
            Ok(DspToUi::AirspyDeviceList(Err(why))) if why == DID_NOT_FINISH
        ));

        assert!(scan.request(&tx), "the next request starts a scan");
        assert!(matches!(
            rx.recv_timeout(ANSWER_TIMEOUT),
            Ok(DspToUi::AirspyDeviceList(Ok(units))) if units == [UNIT]
        ));
    }
}
