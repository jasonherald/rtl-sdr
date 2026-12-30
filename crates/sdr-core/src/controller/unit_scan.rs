//! The scan for connected Airspy units, on a thread of its own.
//!
//! The scan opens every Airspy on the bus and reads its USB descriptors,
//! each request with a timeout of a second. The DSP thread reads no IQ
//! while it waits, and the receiver's block queue holds a tenth of a
//! second at the highest rate. The controller does not use the list: it
//! starts the scan, and the scan's thread sends the answer.

use super::{DspToUi, mpsc};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The serials of the connected units, or why they could not be listed.
pub(super) type ScanResult = Result<Vec<u64>, String>;

/// Lists the connected units. The engine's lister scans the USB bus.
pub(super) type Lister = Arc<dyn Fn() -> ScanResult + Send + Sync>;

const THREAD_NAME: &str = "airspy-unit-scan";
const NOT_AVAILABLE: &str = "The Airspy unit scan is not available";
const DID_NOT_FINISH: &str = "The Airspy unit scan did not finish";

pub(super) struct UnitScan {
    lister: Lister,
    /// Set while a scan thread runs. A request then starts no second one.
    running: Arc<AtomicBool>,
}

impl UnitScan {
    pub fn new(lister: Lister) -> Self {
        Self {
            lister,
            running: Arc::new(AtomicBool::new(false)),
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

    /// Start a scan unless one runs already. The scan's thread sends
    /// `DspToUi::AirspyDeviceList`. Returns `false` for a request during a
    /// running scan: that scan's answer serves it, and no second one starts.
    pub fn request(&self, tx: &mpsc::Sender<DspToUi>) -> bool {
        if self.running.swap(true, Ordering::AcqRel) {
            return false;
        }
        let answer = Answer {
            running: Arc::clone(&self.running),
            tx: tx.clone(),
            result: None,
        };
        let lister = Arc::clone(&self.lister);
        let spawned = std::thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || answer.give(lister()));
        if let Err(error) = spawned {
            // The thread's closure was dropped, and its answer with it.
            tracing::warn!(%error, "Airspy unit scan thread did not start");
        }
        true
    }
}

/// Ends a scan when it is dropped: after the lister returned, after it
/// panicked, or when its thread could not start. The UI rebuilds its unit
/// list on every answer, so each of the three answers.
struct Answer {
    running: Arc<AtomicBool>,
    tx: mpsc::Sender<DspToUi>,
    result: Option<ScanResult>,
}

impl Answer {
    /// The lister returned. The answer is sent as this value is dropped.
    fn give(mut self, result: ScanResult) {
        self.result = Some(result);
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        let result = self
            .result
            .take()
            .unwrap_or_else(|| Err(DID_NOT_FINISH.to_owned()));
        // First, so that a request that follows the answer scans again.
        self.running.store(false, Ordering::Release);
        let _ = self.tx.send(DspToUi::AirspyDeviceList(result));
    }
}
