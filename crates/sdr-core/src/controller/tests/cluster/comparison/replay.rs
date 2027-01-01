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
const DC_AMPLITUDE: f32 = 0.25;
const WEAK_AMPLITUDE: f32 = 0.001;

pub(super) struct Replay {
    rate: [f64; 1],
    translations: [Vec<Complex>; CENTERS.len()],
    index: usize,
    interval: std::ops::Range<usize>,
    cursor: Arc<AtomicUsize>,
    tunes: mpsc::Sender<f64>,
    segment: u64,
    end: usize,
    sweep: Option<Sweep>,
}

// The sweep fixture transmits one scheduled NFM call at an absolute RF
// frequency. Translate it against the actual tune, never the expected grid.
#[derive(Clone, Copy)]
pub(super) struct Burst {
    pub hz: u64,
    pub modulation: Modulation,
    pub tone_hz: Option<f64>,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Modulation {
    Steady(f64),
    Syllables,
    /// As `Steady`, with this amplitude.
    Weak(f32),
    /// Noise with this peak in the whole window.
    Hiss(f32),
}

impl Modulation {
    fn phase(self, t: f64) -> f64 {
        match self {
            Self::Hiss(_) => 0.0,
            Self::Weak(_) => Self::Steady(VOICE_HZ).phase(t),
            Self::Steady(hz) => DEVIATION_HZ / hz * (hz * t).cos(),
            Self::Syllables => {
                let envelope = 0.6 + 0.4 * (4.0 * t).cos();
                envelope * DEVIATION_HZ / VOICE_HZ * (VOICE_HZ * t).cos()
            }
        }
    }

    fn amplitude(self) -> f32 {
        match self {
            Self::Weak(amplitude) => amplitude,
            Self::Hiss(_) => 0.0,
            Self::Steady(_) | Self::Syllables => AMPLITUDE,
        }
    }
}

struct Sweep {
    center: f64,
    /// How many samples a tune is late, as they are in the receiver's queue,
    /// and the tune that is on its way.
    queue: usize,
    tuning: Option<(usize, f64)>,
    gain: f32,
    /// The receiver's own, in the middle of each window.
    dc: f32,
    failures: mpsc::Receiver<SourceError>,
    background: Background,
    bursts: mpsc::Receiver<Burst>,
    current: Option<Burst>,
}

impl Sweep {
    fn read(&mut self, block: &mut [Complex], start: usize, rate: f64) {
        if let Ok(burst) = self.bursts.try_recv() {
            self.current = Some(burst);
        }
        if let Some((_, hz)) = self.tuning.take_if(|(from, _)| *from <= start) {
            self.center = hz;
        }
        self.receive(block, start, rate);
        for sample in block {
            *sample = *sample * self.gain + Complex::new(self.dc, 0.0);
        }
    }

    fn receive(&mut self, block: &mut [Complex], start: usize, rate: f64) {
        if self.background.scale > 0.0 {
            block.fill_with(|| self.background.sample());
        } else {
            block.fill(Complex::default());
        }
        let Some(call) = self.current else { return };
        let offset = call.hz as f64 - self.center;
        if offset.abs() >= rate * 0.5 {
            return; // Ideal front-end rejection outside the sampled window.
        }
        let from = start.max(call.start);
        let to = (start + block.len()).min(call.end);
        if let Modulation::Hiss(peak) = call.modulation {
            let mut hiss = Background::new(peak);
            hiss.seed ^= start as u32;
            for sample in block.iter_mut().take(to.saturating_sub(start)) {
                *sample += hiss.sample();
            }
            return;
        }
        for n in from..to {
            let t = TAU * n as f64 / rate;
            let mut phase = offset * t - call.modulation.phase(t);
            if let Some(hz) = call.tone_hz {
                // Strong enough that even the 120 Hz leak into the 118.8 Hz
                // bin clears the magnitude floor alongside the voice.
                phase -= 450.0 / hz * (hz * t).cos();
            }
            let (q, i) = phase.sin_cos();
            block[n - start] += Complex::new(i as f32, q as f32) * call.modulation.amplitude();
        }
    }
}

struct Background {
    seed: u32,
    scale: f32,
}

impl Background {
    fn new(peak: f32) -> Self {
        Self {
            seed: 0x452f_3d90,
            scale: peak / 32_768.0,
        }
    }

    fn component(&mut self) -> f32 {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let [a, b, ..] = self.seed.to_be_bytes();
        f32::from(i16::from_be_bytes([a, b])) * self.scale
    }

    fn sample(&mut self) -> Complex {
        Complex::new(self.component(), self.component())
    }
}

fn waveform(rate: f64, center: i32, scene: Scene) -> Vec<Complex> {
    let mut noise = Background::new(NOISE);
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
            let background = noise.sample();
            match scene {
                Scene::Noise => background,
                Scene::Dc => background + Complex::new(DC_AMPLITUDE, 0.0),
                Scene::Between => background + carrier(0) * AMPLITUDE,
                Scene::Weak => background + carrier(STEP) * WEAK_AMPLITUDE,
                Scene::Grid(signal) => background + carrier(signal.hz) * AMPLITUDE,
                Scene::Overlap => background + carrier(-STEP) * 0.38 + carrier(STEP) * 0.24,
                Scene::Neighbor => background + carrier(3 * STEP) * 0.8,
                _ => background + carrier(STEP) * AMPLITUDE,
            }
        })
        .collect()
}

impl Replay {
    pub(super) fn sweeping(
        rate: f64,
        cursor: Arc<AtomicUsize>,
        source: LocalReceiver,
        bursts: mpsc::Receiver<Burst>,
        noise: f32,
    ) -> Self {
        Self {
            rate: [rate],
            translations: std::array::from_fn(|_| Vec::new()),
            index: 0,
            cursor,
            tunes: source.tunes,
            segment: 1,
            interval: 0..0,
            end: usize::MAX,
            sweep: Some(Sweep {
                center: f64::from(CENTER),
                queue: 0,
                tuning: None,
                gain: 1.0,
                dc: 0.0,
                failures: source.failures,
                background: Background::new(noise),
                bursts,
                current: None,
            }),
        }
    }

    /// Hand over the samples of the first `queue` after a tune as they were
    /// before it, and add `dc` to all.
    pub(super) fn with_queue(mut self, queue: usize, dc: f32) -> Self {
        if let Some(sweep) = &mut self.sweep {
            sweep.queue = queue;
            sweep.dc = dc;
        }
        self
    }

    pub(super) fn new(
        rate: f64,
        scene: Scene,
        cursor: Arc<AtomicUsize>,
        tunes: mpsc::Sender<f64>,
    ) -> Self {
        Self::at(rate, scene, cursor, tunes, ONSET_MS)
    }

    pub(super) fn at(
        rate: f64,
        scene: Scene,
        cursor: Arc<AtomicUsize>,
        tunes: mpsc::Sender<f64>,
        onset: usize,
    ) -> Self {
        let start = if scene == Scene::Noise { 0 } else { onset };
        let stop = match scene {
            Scene::Short => onset + SHORT_MS,
            Scene::Blip => onset + BLIP_MS,
            _ => DURATION_MS,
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
            sweep: None,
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
    fn tuner_bands(&self) -> &[std::ops::RangeInclusive<u32>] {
        &[TUNER_BAND]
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
        if let Some(sweep) = &mut self.sweep {
            if let Ok(error) = sweep.failures.try_recv() {
                return Err(error);
            }
            self.tunes.send(hz).map_err(|_| SourceError::NotRunning)?;
            let now = self.cursor.load(Ordering::Relaxed);
            sweep.tuning = Some((now + sweep.queue, hz));
            return Ok(());
        }
        let index = CENTERS
            .iter()
            .position(|&offset| {
                f64::from(CENTER.strict_add_signed(offset)).to_bits() == hz.to_bits()
            })
            .ok_or_else(|| SourceError::TuneFailed(format!("unmodeled replay center {hz}")))?;
        self.tunes.send(hz).map_err(|_| SourceError::NotRunning)?;
        self.index = index;
        Ok(())
    }
    fn tune_fresh(&mut self, hz: f64) -> Result<(), SourceError> {
        self.tune(hz)?;
        self.segment += 1;
        Ok(())
    }
    fn read_segment(&self) -> Option<u64> {
        Some(self.segment)
    }
    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        Some(IqLossSnapshot::default())
    }
    fn read_samples(
        &mut self,
        output: &mut [Complex],
        _max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, SourceError> {
        if output.is_empty() {
            return Ok(ReadOutcome::Idle);
        }
        let start = self.cursor.load(Ordering::Relaxed);
        if start >= self.end {
            return Ok(ReadOutcome::EndOfStream);
        }
        let end = self.end.min(start + output.len());
        let block = &mut output[..end - start];
        if let Some(sweep) = &mut self.sweep {
            sweep.read(block, start, self.rate[0]);
            self.cursor.store(end, Ordering::Relaxed);
            return Ok(ReadOutcome::from_count(end - start));
        }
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
        Ok(ReadOutcome::from_count(end - start))
    }
    fn set_gain_profile(&mut self, _manual: bool, gain_tenths: i32) -> Result<(), SourceError> {
        /// Of amplitude.
        const TENTHS_DB_PER_DECADE: f32 = 200.0;
        if let Some(sweep) = &mut self.sweep {
            sweep.gain = 10_f32.powf(gain_tenths as f32 / TENTHS_DB_PER_DECADE);
        }
        Ok(())
    }
}

#[test]
fn fresh_tunes_switch_translation_without_rewinding_or_advancing_on_error() {
    let (tx, rx) = mpsc::channel();
    let clock = Arc::new(AtomicUsize::new(samples(RTL_RATE, ONSET_MS)));
    let mut source = Replay::new(RTL_RATE, Scene::Call, clock.clone(), tx);
    let mut block = [Complex::default(); 17];
    let initial = source.read_segment();
    for (index, center) in CENTERS.into_iter().enumerate() {
        let hz = f64::from(CENTER.strict_add_signed(center));
        source.tune(hz).expect("known center");
        assert_eq!(source.read_segment(), initial);
        let pos = clock.load(Ordering::Relaxed) % samples(RTL_RATE, PERIOD_MS);
        assert_eq!(
            source
                .read_samples(&mut block, std::time::Duration::ZERO)
                .expect("read after tune")
                .sample_count(),
            block.len()
        );
        assert_eq!(block, source.translations[index][pos..pos + block.len()]);
        assert_eq!(
            rx.try_recv().expect("successful tune").to_bits(),
            hz.to_bits()
        );
    }
    let old = source.index;
    let now = clock.load(Ordering::Relaxed);
    assert!(matches!(
        source.tune_fresh(1.0),
        Err(SourceError::TuneFailed(_))
    ));
    assert!(rx.try_recv().is_err());
    assert_eq!(source.index, old);
    assert_eq!(source.read_segment(), initial);
    source.tune_fresh(f64::from(CENTER)).expect("fresh center");
    assert_ne!(source.read_segment(), initial);
    assert_eq!(clock.load(Ordering::Relaxed), now);
    drop(rx);
    assert!(matches!(
        source.tune_fresh(f64::from(CENTER)),
        Err(SourceError::NotRunning)
    ));
}

#[test]
fn reads_straddling_burst_and_eof_leave_the_rest_of_the_buffer_alone() {
    let (tx, _rx) = mpsc::channel();
    let rate = 250_000.0;
    let cursor = Arc::new(AtomicUsize::new(0));
    let mut source = Replay::new(rate, Scene::Short, cursor.clone(), tx);
    let sentinel = Complex::new(2.0, 2.0);
    let mut block = [sentinel; 257];
    let mut previous = 0;
    let mut last = 0;
    loop {
        let read = source
            .read_samples(&mut block, Duration::ZERO)
            .expect("short call replay");
        let ReadOutcome::Samples { count, .. } = read else {
            assert_eq!(read, ReadOutcome::EndOfStream);
            break;
        };
        let n = count.get();
        for (i, sample) in block[..n].iter().enumerate() {
            let present = (samples(rate, ONSET_MS)..samples(rate, ONSET_MS + SHORT_MS))
                .contains(&(previous + i));
            assert_eq!(
                *sample != Complex::default(),
                present,
                "pair {}",
                previous + i
            );
        }
        assert!(block[n..].iter().all(|s| *s == sentinel));
        block.fill(sentinel);
        previous += n;
        last = n;
    }
    assert_eq!(
        source
            .read_samples(&mut [], Duration::ZERO)
            .expect("empty output"),
        ReadOutcome::Idle
    );
    assert_eq!(
        source
            .read_samples(&mut block, Duration::ZERO)
            .expect("still at EOF"),
        ReadOutcome::EndOfStream
    );
    assert!(last > 0 && last < block.len());
    assert_eq!(previous, samples(rate, DURATION_MS));
    assert_eq!(cursor.load(Ordering::Relaxed), previous);
    assert!(block.iter().all(|s| *s == sentinel));
}
