//! Passive identification on one confirmed 48 kHz NFM audio stream.
use super::{
    CTCSS_DEFAULT_THRESHOLD, CTCSS_DOMINANCE_RATIO, CTCSS_MIN_HITS, CTCSS_SAMPLE_RATE_HZ,
    CTCSS_TONES_HZ, CTCSS_WINDOW_SAMPLES, ctcss_tone_index, goertzel_coeff,
};

/// Canonical table entry. An arbitrary floating point value cannot be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtcssTone(usize);

impl CtcssTone {
    pub fn from_hz(hz: f32) -> Option<Self> {
        ctcss_tone_index(hz).map(Self)
    }

    pub fn hz(self) -> f32 {
        CTCSS_TONES_HZ[self.0]
    }
}

/// Accumulated evidence. A conflicting identification is never a suggestion.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CtcssReading {
    #[default]
    Unknown,
    Tone(CtcssTone),
    Mixed,
}

impl CtcssReading {
    #[must_use]
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, value) | (value, Self::Unknown) => value,
            (a, b) if a == b => a,
            _ => Self::Mixed,
        }
    }
}

const TONES: usize = CTCSS_TONES_HZ.len();
// Ignore residual numerical or filter noise even if the normalized score
// is high. A sine at 0.001 peak is already 60 dB below full scale.
const MIN_PEAK: f32 = 0.001;
// A neighboring off-table line (e.g. 120 Hz hum near 118.8 Hz) can win
// every magnitude comparison. Allow at most 45 degrees of phase error
// between consecutive 400 ms windows, about 0.31 Hz near the target.
const MIN_PHASE_COSINE: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Streaming Goertzel states for the supported tones. One bank per active
/// search, no sample history or per-window allocation. Spread the work over
/// successive audio blocks instead of rescanning 400 ms of audio at once.
pub struct CtcssIdentifier {
    coeffs: [f32; TONES],
    first: [f32; TONES],
    second: [f32; TONES],
    samples: usize,
    power: f32,
    candidate: Option<CtcssTone>,
    expected_phase: f32,
    hits: usize,
}

impl Default for CtcssIdentifier {
    fn default() -> Self {
        Self {
            coeffs: std::array::from_fn(|i| {
                goertzel_coeff(CTCSS_TONES_HZ[i], CTCSS_SAMPLE_RATE_HZ)
            }),
            first: [0.0; TONES],
            second: [0.0; TONES],
            samples: 0,
            power: 0.0,
            candidate: None,
            expected_phase: 0.0,
            hits: 0,
        }
    }
}

impl CtcssIdentifier {
    fn clear_window(&mut self) {
        self.samples = 0;
        self.power = 0.0;
        self.first.fill(0.0);
        self.second.fill(0.0);
    }

    /// Call on any break in verified audio, including a silent reply delay.
    pub fn reset(&mut self) {
        self.clear_window();
        self.candidate = None;
        self.hits = 0;
    }

    /// Feed contiguous mono samples at [`CTCSS_SAMPLE_RATE_HZ`] before the
    /// high-pass filter. Report only newly completed sustained windows.
    pub fn observe(&mut self, audio: &[f32]) -> CtcssReading {
        let mut result = CtcssReading::Unknown;
        for &x in audio {
            if !x.is_finite() {
                self.reset();
                continue;
            }
            self.power += x * x;
            for i in 0..TONES {
                let next = x + self.coeffs[i] * self.first[i] - self.second[i];
                self.second[i] = self.first[i];
                self.first[i] = next;
            }
            self.samples += 1;
            if self.samples == CTCSS_WINDOW_SAMPLES {
                result = result.combine(self.finish_window());
                self.clear_window();
            }
        }
        result
    }

    fn finish_window(&mut self) -> CtcssReading {
        let Some(tone) = self.winner() else {
            self.candidate = None;
            self.hits = 0;
            return CtcssReading::Unknown;
        };
        // The final Goertzel state is a complex projection with a fixed
        // phase offset. That offset cancels between equal-length blocks.
        let i = tone.0;
        let omega = std::f32::consts::TAU * tone.hz() / CTCSS_SAMPLE_RATE_HZ;
        let (sin, cos) = omega.sin_cos();
        let phase = (self.second[i] * sin).atan2(self.first[i] - self.second[i] * cos);
        let coherent = (phase - self.expected_phase).cos() >= MIN_PHASE_COSINE;
        if self.candidate != Some(tone) || !coherent {
            self.hits = 0;
        }
        self.candidate = Some(tone);
        self.expected_phase =
            phase + std::f32::consts::TAU * tone.hz() * super::CTCSS_WINDOW_MS / 1000.0;
        self.hits = self.hits.saturating_add(1);
        if self.hits >= CTCSS_MIN_HITS {
            CtcssReading::Tone(tone)
        } else {
            CtcssReading::Unknown
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "19,200 samples fit exactly in f32"
    )]
    fn winner(&self) -> Option<CtcssTone> {
        let n = CTCSS_WINDOW_SAMPLES as f32;
        let rms = (self.power / n).sqrt();
        if !rms.is_finite() || rms <= f32::EPSILON {
            return None;
        }
        let mut best = 0.0;
        let mut runner_up = 0.0_f32;
        let mut index = 0;
        for i in 0..TONES {
            let (a, b) = (self.first[i], self.second[i]);
            let magnitude = super::magnitude_from_states(a, b, self.coeffs[i]);
            if magnitude > best {
                runner_up = best;
                best = magnitude;
                index = i;
            } else {
                runner_up = runner_up.max(magnitude);
            }
        }
        // The runner-up includes non-adjacent users of the same channel.
        (best / (n * rms) >= CTCSS_DEFAULT_THRESHOLD
            && best >= runner_up * CTCSS_DOMINANCE_RATIO
            && 2.0 * best / n >= MIN_PEAK)
            .then_some(CtcssTone(index))
    }
}

#[cfg(test)]
mod tests;
