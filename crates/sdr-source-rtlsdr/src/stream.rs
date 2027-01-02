//! RTL USB reader lifecycle and boundaries between contiguous runs of IQ.
use super::{
    Arc, AtomicBool, Duration, IQ_PAIR_BYTES, Ordering, RAW_BUF_SIZE, RING_FULL_BACKOFF,
    RING_SLOT_EMPTY, RING_SLOT_FULL, RING_SLOTS, ReadOutcome, ReadRetryBudget, RingSlot,
    RtlSdrSource, Source, SourceError, UsbRingBuffer, classify_read, log_buffer_stats,
};

mod log;
use log::Gap;

/// Why the reader thread ended by itself.
#[derive(Debug, Clone)]
pub(super) struct ReaderFailure {
    cause: String,
    /// The driver counts the error as a disconnect.
    unplugged: bool,
}

impl ReaderFailure {
    fn other(cause: &str) -> Self {
        Self {
            cause: cause.to_owned(),
            unplugged: false,
        }
    }
}

impl From<ReaderFailure> for SourceError {
    fn from(failure: ReaderFailure) -> Self {
        let cause = failure.cause;
        if failure.unplugged {
            Self::Disconnected { cause }
        } else {
            Self::ReadFailed(cause)
        }
    }
}

impl UsbRingBuffer {
    fn wake_reader(&self) {
        // Pair with the predicate check under the same lock so a slot
        // published just before the wait cannot lose its notification.
        let _guard = self
            .reader_exited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.ready.notify_one();
    }

    pub(super) fn wait_for_slot(
        &self,
        max_wait: Duration,
    ) -> Result<Option<&RingSlot>, SourceError> {
        let idx = self.read_idx.load(Ordering::Relaxed) % self.slots.len();
        let slot = &self.slots[idx];
        let empty = || slot.state.load(Ordering::Acquire) != RING_SLOT_FULL;
        let failed = || self.failure.get().is_some();
        if empty() {
            let guard = self
                .reader_exited
                .lock()
                .map_err(|_| SourceError::NotRunning)?;
            let (exited, _) = self
                .ready
                .wait_timeout_while(guard, max_wait, |done| !*done && empty() && !failed())
                .map_err(|_| SourceError::NotRunning)?;
            if *exited && !failed() {
                return Err(SourceError::NotRunning);
            }
        }
        if let Some(failure) = self.failure.get() {
            return Err(failure.clone().into());
        }
        Ok((!empty()).then_some(slot))
    }
}

/// Also wakes a blocked DSP read if the USB thread unwinds.
struct ReaderExit<'a>(&'a UsbRingBuffer, &'a AtomicBool);

impl Drop for ReaderExit<'_> {
    fn drop(&mut self) {
        if self.1.load(Ordering::Acquire) {
            // Keeps the cause of a reader that recorded one. A panic did not.
            let _ = self
                .0
                .failure
                .set(ReaderFailure::other("USB reader thread died"));
        }
        let mut exited = self
            .0
            .reader_exited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *exited = true;
        self.0.ready.notify_one();
    }
}

impl Drop for RtlSdrSource {
    fn drop(&mut self) {
        let _ = self.stop_reader();
    }
}

impl RtlSdrSource {
    pub(super) fn start_reader(
        &mut self,
        read: impl FnMut(&mut [u8]) -> Result<usize, librtlsdr_rs::RtlSdrError> + Send + 'static,
    ) -> Result<(), SourceError> {
        let ring = Arc::new(UsbRingBuffer::new(RING_SLOTS, RAW_BUF_SIZE));
        let writer = Arc::clone(&ring);
        let running = Arc::new(AtomicBool::new(true));
        let cancel = Arc::clone(&running);
        let thread = std::thread::Builder::new()
            .name("usb-reader".into())
            .spawn(move || {
                let _exit = ReaderExit(&writer, &cancel);
                run_reader_thread(read, &writer, &cancel, || {
                    std::thread::sleep(RING_FULL_BACKOFF);
                });
            })
            .map_err(|e| SourceError::OpenFailed(format!("Could not start the USB reader: {e}")))?;
        self.running = running;
        self.ring = Some(ring);
        self.reader_thread = Some(thread);
        self.read_segment = self.read_segment.wrapping_add(1);
        Ok(())
    }

    pub(super) fn stop_reader(&mut self) -> Result<(), SourceError> {
        self.running.store(false, Ordering::Release);
        self.ring = None;
        if let Some(thread) = self.reader_thread.take() {
            thread
                .join()
                .map_err(|_| SourceError::ReadFailed("RTL-SDR reader panicked".into()))?;
        }
        Ok(())
    }

    pub(super) fn reopen_at(&mut self, hz: f64) -> Result<(), SourceError> {
        let device = self.device.as_ref().ok_or(SourceError::NotRunning)?;
        self.hardware_freq_hz(hz)?;
        if f64::from(device.sample_rate()).to_bits() != self.sample_rate.to_bits() {
            return Err(SourceError::TuneFailed(
                "RTL-SDR sample rate is unverified".into(),
            ));
        }
        self.restart_for_tune(
            |source| source.tune_now(hz),
            |source| {
                let device = source.device.as_ref().ok_or(SourceError::NotRunning)?;
                device
                    .reset_buffer()
                    .map_err(|e| SourceError::ReadFailed(e.to_string()))?;
                let reader = device.reader();
                Ok(move |buf: &mut [u8]| reader.read_sync(buf))
            },
            Self::start_reader,
        )
    }

    // One in-flight bulk read can still complete after cancellation.
    // Join before tuning, then reset the endpoint and replace the whole
    // ring, including any partially consumed slot. A recovered rejection
    // also needs a new reader at the restored frequency.
    fn restart_for_tune<R>(
        &mut self,
        tune: impl FnOnce(&mut Self) -> Result<(), SourceError>,
        reset: impl FnOnce(&Self) -> Result<R, SourceError>,
        start: impl FnOnce(&mut Self, R) -> Result<(), SourceError>,
    ) -> Result<(), SourceError> {
        if self.reader_thread.is_none() {
            return Err(SourceError::NotRunning);
        }
        let retired = self.ring.take().ok_or(SourceError::NotRunning)?;
        self.stop_reader()?;
        if let Some(failure) = retired.failure.get() {
            return Err(failure.clone().into());
        }
        drop(retired);
        let result = tune(self);
        if matches!(
            result,
            Err(SourceError::TuneRestoreFailed { .. }
                | SourceError::Disconnected { .. }
                | SourceError::NotRunning)
        ) {
            return result;
        }
        reset(self)
            .and_then(|reader| start(self, reader))
            .map_err(|e| {
                let cause = e.cause();
                SourceError::ReadFailed(format!("RTL-SDR stream did not restart ({cause})"))
            })?;
        result
    }
}

fn next_slot<'a>(
    ring: &'a UsbRingBuffer,
    running: &AtomicBool,
    gap: &mut Gap,
    wait: &mut impl FnMut(),
) -> Option<&'a RingSlot> {
    let idx = ring.write_idx.load(Ordering::Relaxed) % ring.slots.len();
    let slot = &ring.slots[idx];
    while slot.state.load(Ordering::Acquire) != RING_SLOT_EMPTY {
        // USB continues to produce samples while the host has nowhere to
        // read them. Conservatively split the stream after backpressure.
        gap.open(log::RING_FULL);
        if !running.load(Ordering::Acquire) {
            return None;
        }
        wait();
    }
    running.load(Ordering::Acquire).then_some(slot)
}

/// Read directly into ring slots with no per-transfer allocation or
/// copy. Inject the bulk read and full-ring wait for hardware-free tests.
fn run_reader_thread(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, librtlsdr_rs::RtlSdrError>,
    ring_writer: &UsbRingBuffer,
    cancel: &AtomicBool,
    mut wait: impl FnMut(),
) {
    tracing::info!("USB reader thread started (ring slots={RING_SLOTS})");

    let mut stats = ReaderStats::new();
    let mut retry_budget = ReadRetryBudget::default();
    let mut gap = Gap::new();

    while cancel.load(Ordering::Acquire) {
        let Some(slot) = next_slot(ring_writer, cancel, &mut gap, &mut wait) else {
            break;
        };
        let Ok(mut data) = slot.data.lock() else {
            tracing::error!("ring slot mutex poisoned");
            let _ = ring_writer
                .failure
                .set(ReaderFailure::other("ring slot mutex poisoned"));
            break;
        };

        // Read directly into the slot.
        let result = read(&mut data);
        let odd = result.as_ref().is_ok_and(|n| n % IQ_PAIR_BYTES != 0);
        let empty = result.is_ok();
        let unplugged = result
            .as_ref()
            .is_err_and(librtlsdr_rs::RtlSdrError::is_disconnected);
        let n = match classify_read(result, &mut retry_budget) {
            ReadOutcome::Data(n) => n,
            ReadOutcome::Retry => {
                gap.read_failed(if empty { log::EMPTY } else { log::TIMEOUT });
                continue;
            }
            ReadOutcome::Fatal(cause) => {
                tracing::warn!("{cause}");
                let _ = ring_writer.failure.set(ReaderFailure { cause, unplugged });
                break;
            }
        };

        stats.observe(&data[..n]);
        drop(data);
        // An incomplete pair makes alignment uncertain. Fail closed for
        // cluster users, while sequential reception keeps whole pairs.
        slot.discontinuity.store(gap.close(odd), Ordering::Relaxed);
        slot.len.store(n, Ordering::Relaxed);
        slot.state.store(RING_SLOT_FULL, Ordering::Release);
        ring_writer.write_idx.fetch_add(1, Ordering::Relaxed);
        ring_writer.wake_reader();
    }
    tracing::debug!("USB reader thread stopped");
}

struct ReaderStats {
    buffers: u32,
    bytes: u64,
    last_log: std::time::Instant,
}

impl ReaderStats {
    fn new() -> Self {
        Self {
            buffers: 0,
            bytes: 0,
            last_log: std::time::Instant::now(),
        }
    }

    fn observe(&mut self, data: &[u8]) {
        self.buffers = self.buffers.saturating_add(1);
        self.bytes = self.bytes.saturating_add(data.len() as u64);
        if self.buffers == 1 {
            log_buffer_stats(data, "first USB buffer received");
        }
        if self.last_log.elapsed() >= Duration::from_secs(5) {
            let mb = self.bytes as f64 / 1_048_576.0;
            tracing::debug!(
                buffers_seen = self.buffers,
                mb_total = format!("{mb:.2}"),
                "USB reader thread heartbeat"
            );
            log_buffer_stats(data, "periodic USB buffer stats");
            self.last_log = std::time::Instant::now();
        }
    }
}

#[cfg(test)]
mod tests;
