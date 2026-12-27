//! A tunable RF source. Every tune selects a different frequency translation
//! of the same transmissions on one continuous sample clock.
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const PERIOD_MS: usize = 20;
const CENTERS: [i32; 4] = [-STEP, 0, STEP, GAP];
const TONE: f64 = 100.0;
const TONE_DEVIATION: f64 = 300.0;
const NOISE: f32 = 0.002;

pub(super) struct Replay {
    rate: [f64; 1],
    translations: [Vec<Complex>; CENTERS.len()],
    index: usize,
    interval: std::ops::Range<usize>,
    cursor: Arc<AtomicUsize>,
    tunes: mpsc::Sender<f64>,
    segment: u64,
    end: usize,
}

fn waveform(rate: f64, center: i32, scene: Scene) -> Vec<Complex> {
    let mut seed = 0x452f_3d90_u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [a, b, ..] = seed.to_be_bytes();
        f32::from(i16::from_be_bytes([a, b])) * (NOISE / 32_768.0)
    };
    // Integer cycles of the carrier, voice and sub-tone in one period.
    // Build outside the timing interval so high rates do not benchmark sin().
    (0..samples(rate, PERIOD_MS))
        .map(|index| {
            let t = TAU * index as f64 / rate;
            let carrier = |offset: i32| {
                let phase = f64::from(offset - center) * t
                    - DEVIATION_HZ / VOICE_HZ * (VOICE_HZ * t).cos()
                    - TONE_DEVIATION / TONE * (TONE * t).cos();
                let (q, i) = phase.sin_cos();
                Complex::new(i as f32, q as f32)
            };
            let background = Complex::new(noise(), noise());
            match scene {
                Scene::Noise => background,
                Scene::Overlap => background + carrier(-STEP) * 0.38 + carrier(STEP) * 0.24,
                Scene::Neighbor => background + carrier(3 * STEP) * 0.8,
                _ => background + carrier(STEP) * AMPLITUDE,
            }
        })
        .collect()
}

impl Replay {
    pub(super) fn new(
        rate: f64,
        scene: Scene,
        cursor: Arc<AtomicUsize>,
        tunes: mpsc::Sender<f64>,
    ) -> Self {
        let start = if scene == Scene::Noise { 0 } else { ONSET_MS };
        let stop = if scene == Scene::Short {
            SHORT_END_MS
        } else {
            DURATION_MS
        };
        Self {
            rate: [rate],
            translations: CENTERS.map(|center| waveform(rate, center, scene)),
            index: if scene == Scene::Third { 3 } else { 1 },
            cursor,
            tunes,
            segment: 1,
            interval: samples(rate, start)..samples(rate, stop),
            end: samples(rate, DURATION_MS),
        }
    }
}

impl Source for Replay {
    fn name(&self) -> &'static str {
        "NFM replay"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn sample_rates(&self) -> &[f64] {
        &self.rate
    }
    fn sample_rate(&self) -> f64 {
        self.rate[0]
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        unreachable!("a scan must preserve the input rate")
    }
    fn tune(&mut self, hz: f64) -> Result<(), SourceError> {
        self.index = CENTERS
            .iter()
            .position(|&offset| {
                f64::from(CENTER.strict_add_signed(offset)).to_bits() == hz.to_bits()
            })
            .expect("unexpected replay center");
        self.tunes.send(hz).unwrap();
        Ok(())
    }
    fn tune_fresh(&mut self, hz: f64) -> Result<(), SourceError> {
        self.segment += 1;
        self.tune(hz)
    }
    fn read_segment(&self) -> Option<u64> {
        Some(self.segment)
    }
    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        Some(IqLossSnapshot::default())
    }
    fn read_samples(&mut self, output: &mut [Complex]) -> Result<usize, SourceError> {
        let start = self.cursor.load(Ordering::Relaxed);
        let end = self.end.min(start + output.len());
        let block = &mut output[..end - start];
        let wave = &self.translations[self.index];
        let mut pos = start;
        while pos < end {
            let slice = &mut block[pos - start..];
            if pos < self.interval.start {
                let skip = slice.len().min(self.interval.start - pos);
                slice[..skip].fill(Complex::default());
                pos += skip;
            } else if pos >= self.interval.end {
                slice.fill(Complex::default());
                break;
            } else {
                let src = &wave[pos % wave.len()..];
                let n = src.len().min(slice.len()).min(self.interval.end - pos);
                slice[..n].copy_from_slice(&src[..n]);
                pos += n;
            }
        }
        self.cursor.store(end, Ordering::Relaxed);
        Ok(end - start)
    }
}
