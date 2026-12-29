//! Voice-activity squelch — speech-shape detectors that gate the
//! speaker path after the RF-level [`PowerSquelch`] and any
//! CTCSS tone gate have already opened.
//!
//! Two detection strategies, selectable at runtime:
//!
//! - **Syllabic** (#270) — detects the 2–10 Hz envelope modulation
//!   characteristic of human speech. Audio is full-wave rectified
//!   to extract its amplitude envelope, bandpass filtered to the
//!   syllabic rate band, and the short-term RMS of that filtered
//!   envelope is compared against a threshold. The input must
//!   also show repeated level changes, since a single step can
//!   excite the filter when a steady tone starts.
//! - **Snr** (#271) — detects voice-band signal energy above
//!   out-of-voice-band noise energy. Parallel bandpass filters
//!   carve the audio into an in-voice-band region (telephone
//!   voice ~300–3000 Hz) and an out-of-voice-band reference
//!   (below 200 Hz + above 5000 Hz); the ratio of their RMS
//!   values, expressed in dB, is compared against a threshold.
//!   Scale-invariant across fading.
//!
//! Both run on the post-demod mono 48 kHz signal in
//! `sdr_radio::af_chain::AfChain` and produce a boolean gate
//! state via [`VoiceSquelch::is_open`]. The gate state is
//! sampled per block; block-level AND-gating with other squelch
//! stages lives in the AF chain, not here.
//!
//! [`PowerSquelch`]: crate::noise::PowerSquelch

use sdr_types::DspError;

/// Canonical audio sample rate the detectors are calibrated for.
/// Matches `sdr-radio::af_chain::DEFAULT_AUDIO_RATE`. Both biquad
/// coefficient sets and the RMS window length depend on this value
/// — a different sample rate would land the filters on different
/// physical frequencies and break the detection bands.
pub const VOICE_SQUELCH_SAMPLE_RATE_HZ: f32 = 48_000.0;

/// Short-window RMS integration length in milliseconds.
///
/// At 4 Hz this covers 40% of a syllable cycle, enough to observe
/// changes in level without waiting for an entire syllable.
pub const VOICE_SQUELCH_RMS_WINDOW_MS: f32 = 100.0;

/// Hold-open time after the last "strong" detector evaluation
/// before the gate actually closes. This is the hang time that
/// keeps brief envelope dips during consonants, pauses between
/// words, or momentary signal fades from chopping audio mid-
/// utterance.
///
/// 500 ms is a common scanner-radio hang time — long enough to
/// bridge the inter-word gap in natural speech (typical 200–400
/// ms) plus a margin for consonants that briefly dip below the
/// detector threshold, short enough that the gate still closes
/// within one comfortable beat after a real transmission ends.
///
/// Works by decrementing a sample-count counter on every weak
/// block and resetting it to the full value on every strong
/// block; the gate only actually flips to closed when the
/// counter hits zero. See [`VoiceSquelch::accept_samples`] for
/// the exact state machine.
pub const VOICE_SQUELCH_HANG_TIME_MS: f32 = 500.0;

/// Hang time in samples at [`VOICE_SQUELCH_SAMPLE_RATE_HZ`].
/// Integer literal with a compile-time sanity check below so
/// a future retune of the ms / rate constants can't silently
/// desync.
pub const VOICE_SQUELCH_HANG_TIME_SAMPLES: usize = 24_000;

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]
const _: () = {
    let derived = (VOICE_SQUELCH_HANG_TIME_MS * VOICE_SQUELCH_SAMPLE_RATE_HZ / 1000.0) as usize;
    assert!(
        derived == VOICE_SQUELCH_HANG_TIME_SAMPLES,
        "VOICE_SQUELCH_HANG_TIME_SAMPLES out of sync with MS / SAMPLE_RATE"
    );
};

/// Short-window RMS length in samples, derived from
/// [`VOICE_SQUELCH_RMS_WINDOW_MS`] at
/// [`VOICE_SQUELCH_SAMPLE_RATE_HZ`].
///
/// Integer literal because the const-eval float → usize cast
/// trips clippy's `cast_*` lints in const context. The compile-
/// time assertion below catches drift if either input constant
/// changes.
pub const VOICE_SQUELCH_RMS_WINDOW_SAMPLES: usize = 4_800;

// Sanity check: if anyone touches the ms or sample rate constants
// without also updating VOICE_SQUELCH_RMS_WINDOW_SAMPLES, this
// fails to compile.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]
const _: () = {
    let derived = (VOICE_SQUELCH_RMS_WINDOW_MS * VOICE_SQUELCH_SAMPLE_RATE_HZ / 1000.0) as usize;
    assert!(
        derived == VOICE_SQUELCH_RMS_WINDOW_SAMPLES,
        "VOICE_SQUELCH_RMS_WINDOW_SAMPLES out of sync with MS / SAMPLE_RATE"
    );
};

/// Tolerance for matching a caller-supplied sample rate against
/// [`VOICE_SQUELCH_SAMPLE_RATE_HZ`]. The biquad coefficients
/// encode the physical sample rate at construction time, so
/// running the detector at a different rate would land the
/// filter bands on the wrong frequencies and break detection.
/// The constructor rejects any rate outside this tolerance.
const SAMPLE_RATE_MATCH_EPSILON_HZ: f32 = 0.5;

// ─── Syllabic detector parameters ────────────────────────────

/// Center frequency of the syllabic-envelope bandpass (Hz).
///
/// Human speech has a characteristic ~4 Hz syllable rate; the
/// BPF centered here with moderate Q captures the 2–10 Hz
/// region where syllable-rate modulation lives while rejecting
/// both DC (slow level changes) and higher-frequency envelope
/// components (which would come from speech formants, not
/// syllabic structure).
const SYLLABIC_BPF_CENTER_HZ: f32 = 4.0;

/// Q factor for the syllabic-envelope bandpass. `Q = 1.5` gives
/// a ~2.7 Hz half-power bandwidth centered at 4 Hz, which
/// approximately covers the 2–6 Hz core of natural speech
/// syllable rate without bleeding into 10+ Hz phonetic detail.
const SYLLABIC_BPF_Q: f32 = 1.5;

/// Default detection threshold for the syllabic detector —
/// unitless because the syllabic envelope RMS is normalized by
/// the full-signal RMS to make it scale-invariant. The detector
/// rejects silence before comparing the ratio to the threshold.
///
/// 0.15 is an empirically reasonable starting point; the value
/// will likely want tuning once real-world scanner audio is
/// available.
pub const VOICE_SQUELCH_SYLLABIC_DEFAULT_THRESHOLD: f32 = 0.15;

// ─── SNR detector parameters ─────────────────────────────────

/// In-voice-band BPF center frequency (Hz) — roughly the
/// geometric midpoint of the telephone voice band 300–3400 Hz.
const SNR_IN_BAND_CENTER_HZ: f32 = 1_000.0;

/// In-voice-band BPF Q. `Q = 0.7` gives a ~1400 Hz bandwidth
/// centered at 1 kHz, roughly spanning 300–1700 Hz — covers
/// the fundamental + first two formants of typical speech
/// where the bulk of voice energy lives.
const SNR_IN_BAND_Q: f32 = 0.7;

/// Out-of-voice-band BPF center frequency (Hz) — high enough
/// to miss sibilance (which has voice energy up to ~7.5 kHz),
/// low enough to catch broadband hiss and adjacent-channel bleed
/// that sits well above the voice band.
const SNR_OUT_OF_BAND_CENTER_HZ: f32 = 12_000.0;

/// Out-of-band BPF Q. Matched to the in-band Q so the two
/// filters have comparable bandwidth; makes the ratio easier
/// to reason about as "power in a typical-voice-bandwidth
/// slice of one region vs. the other."
const SNR_OUT_OF_BAND_Q: f32 = 0.7;

/// Default SNR threshold in dB. `+6 dB` means the in-voice-band
/// RMS has to be at least 2× the out-of-voice-band RMS for the
/// gate to open — comfortable for intelligible voice, tight
/// enough to reject music and pure noise.
pub const VOICE_SQUELCH_SNR_DEFAULT_THRESHOLD_DB: f32 = 6.0;

/// Noise floor clamp (linear) for the SNR ratio divisor. Without
/// this, a silent out-of-voice-band slice produces a division by
/// near-zero and the SNR blows up to +∞, opening the gate on
/// pure silence. Clamping the denominator at a small positive
/// value caps the maximum reported SNR at a sane finite number.
const SNR_OUT_OF_BAND_FLOOR: f32 = 1e-6;

/// User-selectable voice-activity squelch mode.
///
/// `Off` is the default; no gate is applied and audio passes
/// through unchanged (the detectors are not even constructed).
/// `Syllabic(threshold)` and `Snr(threshold_db)` carry their
/// per-variant threshold inline so the DSP layer only has to
/// look at the variant to know what comparison to apply.
///
/// Serialized form: `{"kind":"off"}`,
/// `{"kind":"syllabic","threshold":0.15}`, or
/// `{"kind":"snr","threshold_db":6.0}` — tagged representation
/// so bookmark JSON is self-describing and round-trips cleanly
/// through serde.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum VoiceSquelchMode {
    /// No voice squelch — audio passes through unchanged.
    Off,
    /// Syllabic detector: speech-cadence envelope modulation.
    /// Threshold is unitless (normalized envelope ratio).
    Syllabic {
        /// Detection threshold; compare against
        /// `VOICE_SQUELCH_SYLLABIC_DEFAULT_THRESHOLD`.
        threshold: f32,
    },
    /// SNR detector: voice-band vs out-of-voice-band energy ratio.
    /// Threshold is in dB.
    Snr {
        /// Detection threshold in dB; compare against
        /// `VOICE_SQUELCH_SNR_DEFAULT_THRESHOLD_DB`.
        threshold_db: f32,
    },
}

impl VoiceSquelchMode {
    /// Check the mode's threshold without building a detector:
    /// `Syllabic` needs a finite, positive ratio; `Snr` a finite dB
    /// value; `Off` carries nothing. [`VoiceSquelch::new`] applies the
    /// same rule — this is for callers that must reject a bad mode
    /// before caching it for later (e.g. while it cannot be applied
    /// live).
    ///
    /// # Errors
    ///
    /// Returns [`DspError::InvalidParameter`] describing the bad value.
    pub fn validate(&self) -> Result<(), DspError> {
        match *self {
            Self::Off => Ok(()),
            Self::Syllabic { threshold } => {
                if !threshold.is_finite() || threshold <= 0.0 {
                    return Err(DspError::InvalidParameter(format!(
                        "syllabic threshold must be finite and positive, got {threshold}"
                    )));
                }
                Ok(())
            }
            Self::Snr { threshold_db } => {
                if !threshold_db.is_finite() {
                    return Err(DspError::InvalidParameter(format!(
                        "SNR threshold must be finite, got {threshold_db}"
                    )));
                }
                Ok(())
            }
        }
    }

    /// Returns `true` if the mode is anything other than
    /// [`Self::Off`] — convenient for the UI's "should I show
    /// a threshold slider" check.
    #[must_use]
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }
}

// ─── Biquad BPF ──────────────────────────────────────────────

/// Second-order IIR bandpass biquad, constant-skirt-gain form.
///
/// Coefficients follow the Audio EQ Cookbook (Robert Bristow-
/// Johnson, 2005-09-04):
/// ```text
/// w0    = 2π · f_center / f_s
/// alpha = sin(w0) / (2·Q)
/// b0    =  sin(w0) / 2   (= Q · alpha)
/// b1    =  0
/// b2    = -sin(w0) / 2
/// a0    = 1 + alpha
/// a1    = -2·cos(w0)
/// a2    = 1 - alpha
/// ```
/// Coefficients are normalized by `a0` at construction time so
/// the per-sample loop is six multiplies and four adds with no
/// divisions.
///
/// Private to this module — the syllabic and SNR detectors are
/// the only callers. The existing `sdr-dsp::filter::NotchFilter`
/// has very similar shape but is a band-REJECT filter, not band-
/// PASS, and the cookbook formulas differ in the numerator.
struct BandpassBiquad {
    b0: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl BandpassBiquad {
    fn new(center_hz: f32, q: f32, sample_rate_hz: f32) -> Self {
        let w0 = core::f32::consts::TAU * center_hz / sample_rate_hz;
        let (sin_w0, cos_w0) = w0.sin_cos();
        let alpha = sin_w0 / (2.0 * q);

        // Constant-skirt-gain bandpass (b0 = sin(w0)/2 = Q·alpha).
        let b0_raw = sin_w0 / 2.0;
        let b2_raw = -sin_w0 / 2.0;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha;

        Self {
            b0: b0_raw / a0,
            b2: b2_raw / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    /// Reset delay elements to zero — used on mode change so
    /// stale history doesn't leak across sessions.
    fn reset(&mut self) {
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }

    /// Process a single sample through the BPF, Direct Form I.
    /// Hot path — marked `#[inline]` so the enclosing loop can
    /// flatten the call. Note that `b1 = 0` for the constant-
    /// skirt-gain bandpass so that term is omitted entirely.
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b2 * self.x2 - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

// ─── Rolling RMS ─────────────────────────────────────────────

/// Rolling sum-of-squares over the last
/// [`VOICE_SQUELCH_RMS_WINDOW_SAMPLES`] samples, implemented as
/// a ring buffer over squared inputs. RMS is recovered on demand
/// by dividing by the window length and taking the square root.
///
/// Constant-time per sample regardless of window length — each
/// update adds one squared sample, subtracts the outgoing one,
/// and advances the ring pointer.
struct RollingRms {
    squares: Vec<f32>,
    head: usize,
    sum_sq: f32,
}

impl RollingRms {
    fn new() -> Self {
        Self {
            squares: vec![0.0; VOICE_SQUELCH_RMS_WINDOW_SAMPLES],
            head: 0,
            sum_sq: 0.0,
        }
    }

    fn reset(&mut self) {
        self.squares.fill(0.0);
        self.head = 0;
        self.sum_sq = 0.0;
    }

    /// Push one sample and update the rolling sum.
    #[inline]
    fn push(&mut self, x: f32) {
        let sq = x * x;
        // Subtract the oldest squared sample being overwritten,
        // add the new one. Clamp to 0 on the lower bound so f32
        // rounding can't drive sum_sq negative over long runs.
        self.sum_sq = (self.sum_sq - self.squares[self.head] + sq).max(0.0);
        self.squares[self.head] = sq;
        self.head = (self.head + 1) % VOICE_SQUELCH_RMS_WINDOW_SAMPLES;
    }

    /// Current RMS over the window.
    #[inline]
    fn rms(&self) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let n = VOICE_SQUELCH_RMS_WINDOW_SAMPLES as f32;
        (self.sum_sq / n).sqrt()
    }
}

// ─── Syllabic detector ───────────────────────────────────────

/// Ten 10 ms slices per verdict, each spanning several voice-band cycles.
const SYLLABIC_SLICES: usize = 10;
const SYLLABIC_SLICE_SAMPLES: usize = VOICE_SQUELCH_RMS_WINDOW_SAMPLES / SYLLABIC_SLICES;
const _: () = assert!(SYLLABIC_SLICE_SAMPLES * SYLLABIC_SLICES == VOICE_SQUELCH_RMS_WINDOW_SAMPLES);

/// Fractions of the whole window RMS. Ignore small changes caused
/// by receiver noise and by sampling between the crests of a tone.
const MIN_LEVEL_CHANGE: f32 = 0.02;
const MIN_PEAK_CHANGE: f32 = 0.01;

/// Weight the middle of each slice to reduce RMS ripple from partial
/// tone cycles at the ends. The periodic Hann has mean 0.5, so double
/// its weights to keep steady-state power on the original scale.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
static SLICE_WEIGHTS: std::sync::LazyLock<[f32; SYLLABIC_SLICE_SAMPLES]> =
    std::sync::LazyLock::new(|| {
        std::array::from_fn(|i| {
            2.0 * crate::window::hann(i as f64, SYLLABIC_SLICE_SAMPLES as f64) as f32
        })
    });

/// Accumulate exactly one verdict window. Starting fresh avoids residual
/// energy from a previous word keeping the gate open in digital silence.
#[derive(Default)]
struct SyllabicWindow {
    peaks: [f32; SYLLABIC_SLICES],
    signal_energy: f32,
    slice_energies: [f32; SYLLABIC_SLICES],
    envelope_energy: f32,
}

impl SyllabicWindow {
    #[allow(clippy::cast_precision_loss)]
    fn has_level_changes(&self, signal_rms: f32, minimum_range: f32) -> bool {
        // Noise can have varying peaks even with steady power. Require
        // a corresponding change in the short-term RMS levels.
        let levels = self
            .slice_energies
            .map(|s| (s / SYLLABIC_SLICE_SAMPLES as f32).sqrt());
        let loudest = levels.into_iter().fold(0.0, f32::max);
        let quietest = levels.into_iter().fold(f32::INFINITY, f32::min);
        // A single edge can change two adjacent pairs. Require at
        // least one more change, even if the onset spans a large range.
        loudest - quietest >= minimum_range
            && levels
                .windows(2)
                .filter(|w| (w[1] - w[0]).abs() > MIN_LEVEL_CHANGE * signal_rms)
                .count()
                >= 3
    }

    fn has_sustained_modulation(&self, signal_rms: f32) -> bool {
        // Check the shape of the attack only after the RMS test.
        // Use absolute steps in amplitude. Dividing by the previous
        // level makes a rising syllable look like a decaying ramp.
        let mut changes = [0.0; SYLLABIC_SLICES - 1];
        let mut count = 0;
        for pair in self.peaks.windows(2) {
            let delta = pair[1] - pair[0];
            if delta.abs() > MIN_PEAK_CHANGE * signal_rms {
                changes[count] = delta;
                count += 1;
            }
        }
        if count <= changes.len() / 2 {
            return false;
        }
        // The first two significant changes can straddle the onset,
        // regardless of how many quiet slices came before. Reject
        // a steady carrier if the rest settle in one direction.
        let settling = changes[2..count]
            .windows(2)
            .all(|w| w[0] * w[1] > 0.0 && w[1].abs() < w[0].abs());
        !settling
    }
}

struct SyllabicDetector {
    envelope_bpf: BandpassBiquad,
    window: SyllabicWindow,
    threshold: f32,
}

impl SyllabicDetector {
    fn new(threshold: f32, sample_rate_hz: f32) -> Self {
        Self {
            envelope_bpf: BandpassBiquad::new(
                SYLLABIC_BPF_CENTER_HZ,
                SYLLABIC_BPF_Q,
                sample_rate_hz,
            ),
            window: SyllabicWindow::default(),
            threshold,
        }
    }

    fn reset(&mut self) {
        self.envelope_bpf.reset();
        self.window = SyllabicWindow::default();
    }

    fn set_threshold(&mut self, threshold: f32) {
        self.threshold = threshold;
    }

    /// The caller splits input at verdict boundaries. Index the slices
    /// by sample position, independent of how the source divides reads.
    fn push(&mut self, samples: &[f32], offset: usize) {
        let weights = &*SLICE_WEIGHTS;
        for (i, &x) in samples.iter().enumerate() {
            let rectified = x.abs();
            let slice = (offset + i) / SYLLABIC_SLICE_SAMPLES;
            let peak = &mut self.window.peaks[slice];
            *peak = peak.max(rectified);
            let envelope = self.envelope_bpf.process_sample(rectified);
            self.window.envelope_energy += envelope * envelope;
            let energy = x * x;
            self.window.slice_energies[slice] +=
                energy * weights[(offset + i) % SYLLABIC_SLICE_SAMPLES];
            self.window.signal_energy += energy;
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn verdict(&mut self) -> bool {
        let window = std::mem::take(&mut self.window);
        let n = VOICE_SQUELCH_RMS_WINDOW_SAMPLES as f32;
        let signal_rms = (window.signal_energy / n).sqrt();
        let envelope_rms = (window.envelope_energy / n).sqrt();
        // Look for at least the peak excursion of a sinusoid at the
        // reference RMS level. Relax this guard for sensitive settings,
        // but apply stricter user thresholds only to the filtered RMS.
        // Applying them to both rejects short spoken words (#1174).
        let reference = self.threshold.min(VOICE_SQUELCH_SYLLABIC_DEFAULT_THRESHOLD);
        signal_rms >= SNR_OUT_OF_BAND_FLOOR
            && envelope_rms > self.threshold * signal_rms
            && window.has_level_changes(
                signal_rms,
                core::f32::consts::SQRT_2 * reference * signal_rms,
            )
            && window.has_sustained_modulation(signal_rms)
    }
}

// ─── SNR detector ────────────────────────────────────────────

/// Voice-band vs out-of-voice-band SNR detector.
///
/// Pipeline per sample:
/// 1. Feed the in-band BPF (300–1700 Hz) and update its RMS
/// 2. Feed the out-of-band BPF (high-pass reference region) and
///    update its RMS
/// 3. At end of block, compute `20·log10(in_rms / max(out_rms, floor))`
/// 4. Gate opens when SNR (dB) > threshold
struct SnrDetector {
    in_band_bpf: BandpassBiquad,
    out_of_band_bpf: BandpassBiquad,
    in_band_rms: RollingRms,
    out_of_band_rms: RollingRms,
    threshold_db: f32,
}

impl SnrDetector {
    fn new(threshold_db: f32, sample_rate_hz: f32) -> Self {
        Self {
            in_band_bpf: BandpassBiquad::new(SNR_IN_BAND_CENTER_HZ, SNR_IN_BAND_Q, sample_rate_hz),
            out_of_band_bpf: BandpassBiquad::new(
                SNR_OUT_OF_BAND_CENTER_HZ,
                SNR_OUT_OF_BAND_Q,
                sample_rate_hz,
            ),
            in_band_rms: RollingRms::new(),
            out_of_band_rms: RollingRms::new(),
            threshold_db,
        }
    }

    fn reset(&mut self) {
        self.in_band_bpf.reset();
        self.out_of_band_bpf.reset();
        self.in_band_rms.reset();
        self.out_of_band_rms.reset();
    }

    fn set_threshold_db(&mut self, threshold_db: f32) {
        self.threshold_db = threshold_db;
    }

    /// Feed mono audio into the band filters and rolling RMS
    /// trackers. No verdict — see [`Self::verdict`].
    fn push(&mut self, samples: &[f32]) {
        for &x in samples {
            let in_band = self.in_band_bpf.process_sample(x);
            let out_band = self.out_of_band_bpf.process_sample(x);
            self.in_band_rms.push(in_band);
            self.out_of_band_rms.push(out_band);
        }
    }

    /// Gate verdict from the current rolling-RMS state.
    fn verdict(&self) -> bool {
        let in_rms = self.in_band_rms.rms();
        let out_rms = self.out_of_band_rms.rms().max(SNR_OUT_OF_BAND_FLOOR);
        // Pure-silence guard: if the in-band is at or below the
        // floor too, skip the ratio entirely — nothing to gate.
        if in_rms < SNR_OUT_OF_BAND_FLOOR {
            return false;
        }
        let snr_db = 20.0 * (in_rms / out_rms).log10();
        snr_db > self.threshold_db
    }
}

// ─── Public VoiceSquelch ─────────────────────────────────────

/// Top-level voice-activity squelch. Owns the active detector
/// (if any) and the current gate state. Construct once per
/// session, feed blocks of mono audio via
/// [`Self::accept_samples`], and consume the boolean returned
/// by [`Self::is_open`].
///
/// Off mode is cheap: no detector is constructed, `accept_samples`
/// is a no-op, and `is_open` always returns `true` (gate is
/// permanently open). Caller can treat `is_open` uniformly.
pub struct VoiceSquelch {
    mode: VoiceSquelchMode,
    sample_rate_hz: f32,
    syllabic: Option<SyllabicDetector>,
    snr: Option<SnrDetector>,
    open: bool,
    /// Samples remaining before the gate actually transitions
    /// from open to closed. Driven by [`VOICE_SQUELCH_HANG_TIME_SAMPLES`]
    /// — see [`Self::accept_samples`] for the state machine. Zero
    /// when the gate is closed OR when the mode is `Off` (which
    /// is always-open anyway).
    hang_samples_remaining: usize,
    /// Samples fed since the last verdict; a verdict is taken every
    /// [`VOICE_SQUELCH_RMS_WINDOW_SAMPLES`] samples of audio
    /// regardless of how calls split the stream.
    window_fill: usize,
}

impl VoiceSquelch {
    /// Construct a new voice squelch in the given mode at the
    /// canonical sample rate.
    ///
    /// # Errors
    ///
    /// Returns [`DspError::InvalidParameter`] if `sample_rate_hz`
    /// differs from [`VOICE_SQUELCH_SAMPLE_RATE_HZ`] by more than
    /// `SAMPLE_RATE_MATCH_EPSILON_HZ`, or if the mode fails
    /// [`VoiceSquelchMode::validate`]: a `Syllabic` threshold must be
    /// finite and strictly positive, an `Snr` threshold finite.
    pub fn new(mode: VoiceSquelchMode, sample_rate_hz: f32) -> Result<Self, DspError> {
        if !sample_rate_hz.is_finite() {
            return Err(DspError::InvalidParameter(format!(
                "voice squelch sample rate must be finite, got {sample_rate_hz}"
            )));
        }
        // Only enforce the canonical-sample-rate check when the
        // mode actually builds a detector. `Off` constructs no
        // filters and never touches the RMS path, so gating it
        // on the 48 kHz sample rate would break headless or
        // future non-48-kHz audio pipelines whose `AfChain`
        // instantiates `VoiceSquelch::new(Off, rate)`
        // unconditionally at startup — the detector wouldn't be
        // active but the constructor would still fail. The rate
        // is baked into each biquad's coefficients at build
        // time, so when the user does flip to Syllabic or Snr
        // on a non-48-kHz chain, `set_mode` will surface the
        // mismatch then (and the AfChain-level rate check has
        // already rejected non-48-kHz chains at
        // [`sdr_radio::af_chain::AfChain::new`] in practice).
        if mode.is_active()
            && (sample_rate_hz - VOICE_SQUELCH_SAMPLE_RATE_HZ).abs() > SAMPLE_RATE_MATCH_EPSILON_HZ
        {
            return Err(DspError::InvalidParameter(format!(
                "voice squelch is calibrated for {VOICE_SQUELCH_SAMPLE_RATE_HZ} Hz, got {sample_rate_hz}"
            )));
        }

        mode.validate()?;
        let (syllabic, snr) = match mode {
            VoiceSquelchMode::Off => (None, None),
            VoiceSquelchMode::Syllabic { threshold } => {
                (Some(SyllabicDetector::new(threshold, sample_rate_hz)), None)
            }
            VoiceSquelchMode::Snr { threshold_db } => {
                (None, Some(SnrDetector::new(threshold_db, sample_rate_hz)))
            }
        };

        // Off mode starts open (gate is permanently open); other
        // modes start closed and have to warm up the detector
        // before opening. This matches the CTCSS behavior — gate
        // is closed at start and has to confirm before it opens.
        let open = matches!(mode, VoiceSquelchMode::Off);

        Ok(Self {
            mode,
            sample_rate_hz,
            syllabic,
            snr,
            open,
            hang_samples_remaining: 0,
            window_fill: 0,
        })
    }

    /// Current squelch mode.
    pub fn mode(&self) -> VoiceSquelchMode {
        self.mode
    }

    /// Current gate state. `true` means audio should flow through
    /// to the speaker; `false` means mute. Always `true` in Off
    /// mode.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Reset detector state to "closed" and drop any history
    /// that survived from the previous block. Called on mode
    /// change or session boundary.
    pub fn reset(&mut self) {
        if let Some(s) = &mut self.syllabic {
            s.reset();
        }
        if let Some(s) = &mut self.snr {
            s.reset();
        }
        self.open = matches!(self.mode, VoiceSquelchMode::Off);
        self.hang_samples_remaining = 0;
        self.window_fill = 0;
    }

    /// Swap the mode in place. Drops the previous detector (if
    /// any) and constructs a new one. Only SNR uses RMS ring buffers.
    ///
    /// # Errors
    ///
    /// Propagates validation errors from [`Self::new`] with the
    /// previous state preserved unchanged on failure.
    pub fn set_mode(&mut self, mode: VoiceSquelchMode) -> Result<(), DspError> {
        // Build the replacement first. If it errors we leave
        // `self` unchanged so a bad setter call doesn't leave
        // the caller with a half-constructed squelch.
        let replacement = Self::new(mode, self.sample_rate_hz)?;
        *self = replacement;
        Ok(())
    }

    /// Update the threshold of the active detector. Returns
    /// [`DspError::InvalidParameter`] if the threshold is non-
    /// finite; the setter is a silent no-op in Off mode.
    pub fn set_threshold(&mut self, threshold: f32) -> Result<(), DspError> {
        if !threshold.is_finite() {
            return Err(DspError::InvalidParameter(format!(
                "voice squelch threshold must be finite, got {threshold}"
            )));
        }
        match &mut self.mode {
            VoiceSquelchMode::Off => {}
            VoiceSquelchMode::Syllabic { threshold: t } => {
                if threshold <= 0.0 {
                    return Err(DspError::InvalidParameter(format!(
                        "syllabic threshold must be positive, got {threshold}"
                    )));
                }
                *t = threshold;
                if let Some(s) = &mut self.syllabic {
                    s.set_threshold(threshold);
                }
            }
            VoiceSquelchMode::Snr { threshold_db } => {
                *threshold_db = threshold;
                if let Some(s) = &mut self.snr {
                    s.set_threshold_db(threshold);
                }
            }
        }
        Ok(())
    }

    /// Feed a block of mono audio samples and update the gate
    /// state. Returns the post-update `is_open` value so callers
    /// that only care about the latest state don't have to follow
    /// up with a separate call.
    ///
    /// # Hang-time hysteresis
    ///
    /// The gate does NOT flip straight from open to closed on a
    /// single weak-block evaluation. That would chop audio mid-
    /// word whenever a consonant or brief pause dips below the
    /// detector's threshold. Instead:
    ///
    /// - Each "strong" verdict window (detector reports open)
    ///   resets a `hang_samples_remaining` counter to
    ///   [`VOICE_SQUELCH_HANG_TIME_SAMPLES`] (500 ms by default).
    /// - Each "weak" verdict window (detector reports closed)
    ///   decrements the counter by one window
    ///   ([`VOICE_SQUELCH_RMS_WINDOW_SAMPLES`]).
    /// - The gate only actually transitions to closed when the
    ///   counter hits zero — i.e. after 500 ms of sustained
    ///   weakness with no intervening strong window.
    ///
    /// The detectors judge from the RMS over the last
    /// [`VOICE_SQUELCH_RMS_WINDOW_SAMPLES`] (100 ms), so a verdict is
    /// taken — and the hang counter charged by one window — every
    /// time that many samples of audio have accumulated, counted
    /// across calls. Gate timing is therefore identical whether the
    /// stream arrives in 7-sample, 10 ms or 1 s blocks; a verdict
    /// can trail the audio by up to one window. Judging each call
    /// once by its last 100 ms and charging its whole length drained
    /// the hang budget in one look on large blocks (#777), and
    /// judging every small block reloaded or bled it at a cadence
    /// set by the callback size (CR on PR #797).
    ///
    /// Opening is immediate (first strong window after a closed
    /// state flips the gate open and resets the counter); only
    /// the close direction is gated by hang time. This is the
    /// standard scanner-squelch pattern.
    ///
    /// `Off` mode bypasses the whole state machine and always
    /// returns `true`.
    pub fn accept_samples(&mut self, samples: &[f32]) -> bool {
        if samples.is_empty() {
            return self.open;
        }

        // Off mode short-circuit: no detector, gate permanently
        // open, hang counter irrelevant.
        if matches!(self.mode, VoiceSquelchMode::Off) {
            self.open = true;
            return true;
        }

        let mut rest = samples;
        while !rest.is_empty() {
            let take = (VOICE_SQUELCH_RMS_WINDOW_SAMPLES - self.window_fill).min(rest.len());
            let (head, tail) = rest.split_at(take);
            self.push(head);
            self.window_fill += take;
            if self.window_fill == VOICE_SQUELCH_RMS_WINDOW_SAMPLES {
                self.window_fill = 0;
                self.judge_window();
            }
            rest = tail;
        }
        self.open
    }

    /// Feed audio into whichever detector is active.
    fn push(&mut self, samples: &[f32]) {
        match self.mode {
            VoiceSquelchMode::Off => {}
            VoiceSquelchMode::Syllabic { .. } => {
                if let Some(d) = &mut self.syllabic {
                    d.push(samples, self.window_fill);
                }
            }
            VoiceSquelchMode::Snr { .. } => {
                if let Some(d) = &mut self.snr {
                    d.push(samples);
                }
            }
        }
    }

    /// Take one window's verdict and apply the hang-time state
    /// machine, charging the counter by one window on a weak verdict.
    fn judge_window(&mut self) {
        let strong = match self.mode {
            VoiceSquelchMode::Off => return,
            VoiceSquelchMode::Syllabic { .. } => self
                .syllabic
                .as_mut()
                .is_some_and(SyllabicDetector::verdict),
            VoiceSquelchMode::Snr { .. } => self.snr.as_ref().is_some_and(SnrDetector::verdict),
        };

        if strong {
            // Strong verdict: open the gate immediately and
            // fully reload the hang counter so the next weak
            // block has the full 500 ms to elapse before we
            // consider closing.
            self.open = true;
            self.hang_samples_remaining = VOICE_SQUELCH_HANG_TIME_SAMPLES;
        } else if self.open {
            // Weak verdict while the gate is open: bleed the
            // hang counter down by one window.
            // `saturating_sub` is important — the final block
            // before close might carry more samples than the
            // remaining budget, and we don't want an underflow
            // panic.
            self.hang_samples_remaining = self
                .hang_samples_remaining
                .saturating_sub(VOICE_SQUELCH_RMS_WINDOW_SAMPLES);
            if self.hang_samples_remaining == 0 {
                self.open = false;
            }
        }
        // Weak verdict while already closed: stay closed. No
        // state change. (Hang counter is already at 0 in this
        // branch so nothing to decrement anyway.)
    }
}

#[cfg(test)]
#[allow(
    clippy::float_cmp,
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
mod tests;
