//! Lock-based shared FFT display buffer.
//!
//! Single-producer (the DSP thread) / single-consumer (the rendering side —
//! the GTK main loop) primitive that lets the consumer pull the latest FFT
//! frame without per-frame allocation.
//!
//! The DSP thread writes new frames into the buffer via [`SharedFftBuffer::write_frame`]
//! (crate-private — only the controller calls it). The consumer drains via
//! [`SharedFftBuffer::take_if_ready`], which is **lock-free on the fast path**
//! when no new frame is available and acquires the mutex only for a short
//! `memcpy` when one is.
//!
//! ## Why a `Mutex<Vec<f32>>` and not a triple buffer / SPSC ring
//!
//! The FFT rate (~20 fps default) is far below render-loop rates, the
//! payload is small (a few KB), and the consumer never blocks the producer
//! because the writer always wins on contention (the `ready` flag is set
//! after the lock is released). A lock-free triple buffer would buy nothing
//! at this rate and adds complexity. We picked the simplest correct thing.
//!
//! ## Why not use a channel
//!
//! `mpsc::Sender<Vec<f32>>` would allocate a fresh `Vec<f32>` per frame on
//! the DSP thread and free it on the consumer thread, which fragments the
//! glibc arena heap on Linux long-running processes (the same reason
//! `src/main.rs` calls `mallopt(M_ARENA_MAX, 4)`). The shared buffer reuses
//! one allocation forever.

/// The raw, pre-decimation frequency axis captured with a display FFT.
/// Center is in user-facing RF coordinates, before the upconverter offset.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct FftGeometry {
    pub source_id: crate::messages::SourceSelectionId,
    pub local_tuner: bool,
    pub converter_offset_hz: f64,
    /// Invert IQ was on: the bins are turned around their centre, compared
    /// with the samples as the source delivered them.
    pub iq_inverted: bool,
    pub center_hz: f64,
    pub span_hz: f64,
    pub cluster_center_hz: Option<u64>,
}

struct Frame {
    bins: Vec<f32>,
    geometry: FftGeometry,
}

/// Shared FFT display buffer — written by the DSP thread, read by whatever
/// consumer is rendering the spectrum.
pub struct SharedFftBuffer {
    buf: std::sync::Mutex<Frame>,
    ready: std::sync::atomic::AtomicBool,
}

impl SharedFftBuffer {
    /// Create a new shared buffer with the given initial size.
    ///
    /// The buffer is resized on the first `write` if the producer hands in
    /// a slice of a different length, so the initial size is just a hint
    /// to avoid one early reallocation.
    #[must_use]
    pub fn new(size: usize) -> Self {
        Self {
            buf: std::sync::Mutex::new(Frame {
                bins: vec![0.0; size],
                geometry: FftGeometry::default(),
            }),
            ready: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Seed a single frame for downstream tests without opening a receiver.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn test_frame(data: &[f32], geometry: FftGeometry) -> Self {
        let buffer = Self::new(data.len());
        buffer.write_frame(data, geometry);
        buffer
    }

    #[cfg(test)]
    fn write(&self, data: &[f32]) {
        self.write_frame(data, FftGeometry::default());
    }

    /// Publish bins and their capture geometry under the same lock.
    pub(crate) fn write_frame(&self, data: &[f32], geometry: FftGeometry) {
        let mut buf = match self.buf.lock() {
            Ok(buf) => buf,
            Err(poisoned) => poisoned.into_inner(),
        };
        buf.geometry = geometry;
        buf.bins.resize(data.len(), 0.0);
        buf.bins.copy_from_slice(data);
        self.ready.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Consumer: read the latest FFT frame if a new one is ready.
    ///
    /// Returns `false` and does not invoke `f` when no new frame has been
    /// published since the previous call (lock-free fast path on the
    /// no-new-frame case). Returns `true` and synchronously invokes `f`
    /// with a borrow of the current buffer when a new frame is available.
    ///
    /// The borrow handed to `f` is valid only for the duration of the
    /// callback — copy out what you need.
    ///
    /// ## Race avoidance
    ///
    /// The `ready` flag is cleared **after** the buffer mutex is held, not
    /// before. If we cleared `ready` first and then locked, a writer could
    /// slip in between and publish a brand-new frame; we would then read
    /// the new buffer but leave `ready = false`, so the next poll would
    /// see no new data and the just-published frame would be redelivered
    /// as "fresh" only on the *following* tick. By clearing under the
    /// lock, the `write → set ready` and `lock → clear ready → read`
    /// sequences are linearizable: the consumer either sees the writer's
    /// frame and clears the flag, or it sees no frame and leaves the flag
    /// for the next call.
    ///
    /// Mutex poisoning is recovered via `into_inner()` so a panic in the
    /// writer cannot cause `take_if_ready` to silently return `true`
    /// without ever calling `f`.
    pub fn take_if_ready<F: FnOnce(&[f32])>(&self, f: F) -> bool {
        self.take_frame_if_ready(|data, _| f(data))
    }

    /// Like [`Self::take_if_ready`], including the verified receiver center
    /// for a Linux cluster visit. Ordinary frames have no cluster tag.
    pub fn take_frame_if_ready<F: FnOnce(&[f32], Option<u64>)>(&self, f: F) -> bool {
        self.take_with_geometry(|data, geometry| f(data, geometry.cluster_center_hz))
    }

    /// Like [`Self::take_if_ready`], including the axis for these bins.
    pub fn take_with_geometry(&self, f: impl FnOnce(&[f32], FftGeometry)) -> bool {
        // Lock-free fast path: skip the mutex if there's clearly nothing
        // to read. A spurious "ready=true" here is fine — we recheck
        // under the lock below.
        if !self.ready.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }

        let buf = match self.buf.lock() {
            Ok(buf) => buf,
            Err(poisoned) => poisoned.into_inner(),
        };

        // Recheck-and-clear under the mutex. If a racing reader (or
        // some other coincidence) cleared the flag between our `load`
        // above and this `swap`, bail out cleanly without invoking `f`.
        if !self.ready.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return false;
        }

        f(&buf.bins, buf.geometry);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overwriting_a_visit_replaces_both_center_and_bins() {
        let buf = SharedFftBuffer::new(1);
        let visit = FftGeometry {
            source_id: crate::messages::SourceSelectionId(5),
            center_hz: 200.0,
            span_hz: 2_500_000.0,
            cluster_center_hz: Some(200),
            ..FftGeometry::default()
        };
        buf.write(&[1.0]);
        buf.write_frame(&[2.0], visit);
        assert!(buf.take_with_geometry(|data, geometry| {
            assert_eq!(geometry, visit);
            assert_eq!(data, &[2.0]);
        }));
        buf.write(&[3.0]);
        assert!(buf.take_frame_if_ready(|_, center| assert_eq!(center, None)));
    }

    #[test]
    fn write_then_take_returns_data() {
        let buf = SharedFftBuffer::new(4);
        buf.write(&[1.0, 2.0, 3.0, 4.0]);

        let mut got: Vec<f32> = Vec::new();
        let was_ready = buf.take_if_ready(|data| {
            got.extend_from_slice(data);
        });

        assert!(was_ready);
        assert_eq!(got, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn take_returns_false_when_no_new_frame() {
        let buf = SharedFftBuffer::new(4);
        buf.write(&[1.0, 2.0, 3.0, 4.0]);

        // First take consumes the frame.
        assert!(buf.take_if_ready(|_| {}));

        // Second take has no fresh data — must not invoke the callback.
        let mut called = false;
        let was_ready = buf.take_if_ready(|_| called = true);
        assert!(!was_ready);
        assert!(!called);
    }

    #[test]
    fn write_resizes_when_payload_grows() {
        let buf = SharedFftBuffer::new(2);
        buf.write(&[1.0, 2.0, 3.0, 4.0, 5.0]);

        let mut got_len = 0;
        buf.take_if_ready(|data| {
            got_len = data.len();
        });
        assert_eq!(got_len, 5);
    }

    #[test]
    fn write_overwrites_unread_frame() {
        let buf = SharedFftBuffer::new(4);
        buf.write(&[1.0, 2.0, 3.0, 4.0]);
        buf.write(&[9.0, 9.0, 9.0, 9.0]);

        let mut got: Vec<f32> = Vec::new();
        buf.take_if_ready(|data| got.extend_from_slice(data));
        assert_eq!(got, vec![9.0, 9.0, 9.0, 9.0]);
    }
}
