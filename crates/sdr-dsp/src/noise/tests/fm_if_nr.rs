//! FM IF noise reduction.
use super::*;

#[test]
fn test_fm_if_nr_preserves_tone() {
    use core::f32::consts::PI;

    // Generate a pure tone at bin 8 of a 256-point FFT — it should survive NR.
    let fft_size = 256;
    let mut nr = FmIfNoiseReduction::with_fft_size(fft_size).unwrap();
    let tone_bin = 8;
    let input: Vec<Complex> = (0..fft_size)
        .map(|i| {
            let phase = 2.0 * PI * (tone_bin as f32) * (i as f32) / (fft_size as f32);
            Complex::new(phase.cos(), phase.sin())
        })
        .collect();
    let mut output = vec![Complex::default(); fft_size];
    let count = nr.process(&input, &mut output).unwrap();
    assert_eq!(count, fft_size);

    // Verify the dominant output bin matches the input tone bin.
    let mut planner = FftPlanner::new();
    let fft = planner.plan_fft_forward(fft_size);
    let mut spectrum: Vec<RustFftComplex<f32>> = output
        .iter()
        .map(|s| RustFftComplex::new(s.re, s.im))
        .collect();
    fft.process(&mut spectrum);
    let dominant_bin = spectrum
        .iter()
        .enumerate()
        .max_by(|a, b| {
            let ma = a.1.re * a.1.re + a.1.im * a.1.im;
            let mb = b.1.re * b.1.re + b.1.im * b.1.im;
            ma.partial_cmp(&mb).unwrap()
        })
        .map_or(0, |(i, _)| i);
    assert_eq!(
        dominant_bin, tone_bin,
        "recovered dominant bin should match tone_bin"
    );

    // Energy should be above a minimum floor (Nuttall window + single-bin
    // selection reduces passthrough to ~10-15%).
    let energy: f32 = output.iter().map(|s| s.re * s.re + s.im * s.im).sum();
    let input_energy: f32 = input.iter().map(|s| s.re * s.re + s.im * s.im).sum();
    assert!(
        energy > input_energy * MIN_ENERGY_RATIO,
        "tone energy ratio {} below MIN_ENERGY_RATIO {MIN_ENERGY_RATIO}",
        energy / input_energy
    );
}

#[test]
fn test_fm_if_nr_reduces_noise() {
    // A tone + broadband noise: output energy should be less than input energy
    // because NR zeroes the noise bins.
    let fft_size = 256;
    let mut nr = FmIfNoiseReduction::with_fft_size(fft_size).unwrap();

    // Deterministic "noise": many tones across the spectrum.
    let input: Vec<Complex> = (0..fft_size)
        .map(|i| {
            let tone = (2.0 * core::f32::consts::PI * 8.0 * (i as f32) / fft_size as f32).cos();
            // Add energy at many other bins (pseudo-noise).
            let noise = (0.3 * (i as f32 * 1.7).sin())
                + (0.2 * (i as f32 * 3.1).cos())
                + (0.15 * (i as f32 * 7.3).sin());
            Complex::new(tone + noise, 0.0)
        })
        .collect();
    let mut output = vec![Complex::default(); fft_size];
    nr.process(&input, &mut output).unwrap();

    let input_energy: f32 = input.iter().map(|s| s.re * s.re + s.im * s.im).sum();
    let output_energy: f32 = output.iter().map(|s| s.re * s.re + s.im * s.im).sum();
    assert!(
        output_energy < input_energy * 0.9,
        "NR should reduce broadband energy, ratio = {}",
        output_energy / input_energy
    );
}

#[test]
fn test_fm_if_nr_invalid_size() {
    assert!(FmIfNoiseReduction::with_fft_size(0).is_err());
}

#[test]
fn test_fm_if_nr_buffer_too_small() {
    let mut nr = FmIfNoiseReduction::new().unwrap();
    let input = [Complex::default(); 300];
    let mut output = [Complex::default(); 100];
    assert!(nr.process(&input, &mut output).is_err());
}

// ---- FM-IF-NR streaming fixture parameters (#773) ----
/// Default block size of `FmIfNoiseReduction::new()`.
const FMIF_FFT: usize = FM_IF_NR_FFT_SIZE;
/// Tone bin (cycles per block) and noise amplitude of the fixture.
const FMIF_TONE_BIN: f32 = 37.0;
const FMIF_NOISE_AMPLITUDE: f32 = 0.3;
/// Whole-stream length for the chunking / small-chunk tests, in blocks.
const FMIF_STREAM_BLOCKS: usize = 12;
/// A chunk size that is not a multiple of the block (exposes the old
/// double-emission) and one smaller than a block (exposes the old
/// passthrough latch).
const FMIF_ODD_CHUNK: usize = 300;
const FMIF_SMALL_CHUNK: usize = 100;
/// Partial remainder appended for the flush test.
const FMIF_FLUSH_TAIL: usize = 100;
/// `flush` emits at most two blocks.
const FMIF_FLUSH_CAPACITY: usize = 2 * FMIF_FFT;
/// Sample-equality tolerance between two runs.
const FMIF_SAMPLE_TOL: f32 = 1e-4;

fn fmif_close(a: Complex, b: Complex) -> bool {
    (a.re - b.re).abs() < FMIF_SAMPLE_TOL && (a.im - b.im).abs() < FMIF_SAMPLE_TOL
}

/// Tone + deterministic noise for FM-IF-NR streaming tests.
fn fmif_test_signal(len: usize) -> Vec<Complex> {
    let mut seed: u32 = 0x1234_5678;
    (0..len)
        .map(|i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 8) as f32 / 16_777_216.0 - 0.5;
            let theta = 2.0 * core::f32::consts::PI * FMIF_TONE_BIN * i as f32 / FMIF_FFT as f32;
            Complex::new(
                theta.cos() + FMIF_NOISE_AMPLITUDE * noise,
                theta.sin() + FMIF_NOISE_AMPLITUDE * noise,
            )
        })
        .collect()
}

fn run_fmif_chunked(input: &[Complex], chunk: usize) -> Vec<Complex> {
    let mut nr = FmIfNoiseReduction::new().unwrap();
    let mut out = Vec::new();
    for c in input.chunks(chunk) {
        let mut buf = vec![Complex::default(); c.len()];
        let n = nr.process(c, &mut buf).unwrap();
        out.extend_from_slice(&buf[..n]);
    }
    out
}

/// #773 — the output stream must be the same sample sequence regardless
/// of how the input is chunked (no duplicated or reordered tails).
#[test]
fn fm_if_nr_output_is_chunking_independent() {
    let input = fmif_test_signal(FMIF_FFT * FMIF_STREAM_BLOCKS);
    let whole = run_fmif_chunked(&input, input.len());
    let odd = run_fmif_chunked(&input, FMIF_ODD_CHUNK);
    let n = whole.len().min(odd.len());
    assert!(
        n >= FMIF_FFT * (FMIF_STREAM_BLOCKS - 2),
        "too little output to compare: {n}"
    );
    for i in 0..n {
        assert!(
            fmif_close(whole[i], odd[i]),
            "sample {i} differs between whole-buffer and {FMIF_ODD_CHUNK}-sample chunking: {:?} vs {:?}",
            whole[i],
            odd[i]
        );
    }
}

/// #773 (CR) — at end of stream, `flush` must emit the buffered partial
/// block so every input sample comes out exactly once, in order.
#[test]
fn fm_if_nr_flush_emits_every_buffered_sample() {
    let input = fmif_test_signal(FMIF_FFT * 4 + FMIF_FLUSH_TAIL);
    let mut nr = FmIfNoiseReduction::new().unwrap();
    let mut out = Vec::new();
    for c in input.chunks(FMIF_ODD_CHUNK) {
        let mut buf = vec![Complex::default(); c.len()];
        let n = nr.process(c, &mut buf).unwrap();
        out.extend_from_slice(&buf[..n]);
    }
    assert!(
        out.len() < input.len(),
        "some samples should still be buffered"
    );
    let mut tail = vec![Complex::default(); FMIF_FLUSH_CAPACITY];
    let n = nr.flush(&mut tail).unwrap();
    out.extend_from_slice(&tail[..n]);
    assert_eq!(
        out.len(),
        input.len(),
        "flush must account for every input sample"
    );
    // Flushing twice emits nothing more.
    assert_eq!(nr.flush(&mut tail).unwrap(), 0);
    // The whole-buffer run (plus flush) must produce the same sequence.
    let mut whole = FmIfNoiseReduction::new().unwrap();
    let mut wbuf = vec![Complex::default(); input.len()];
    let wn = whole.process(&input, &mut wbuf).unwrap();
    let mut wout = wbuf[..wn].to_vec();
    let wf = whole.flush(&mut tail).unwrap();
    wout.extend_from_slice(&tail[..wf]);
    assert_eq!(wout.len(), out.len());
    for i in 0..out.len() {
        assert!(fmif_close(wout[i], out[i]), "sample {i} differs");
    }
}

/// #773 — input chunks smaller than the FFT block must still be
/// processed (not latch into raw passthrough forever).
#[test]
fn fm_if_nr_small_chunks_keep_processing() {
    let input = fmif_test_signal(FMIF_FFT * FMIF_STREAM_BLOCKS);
    let out = run_fmif_chunked(&input, FMIF_SMALL_CHUNK);
    // Allow up to two blocks of latency, but everything else must come out…
    assert!(
        out.len() + FMIF_FLUSH_CAPACITY >= input.len(),
        "emitted only {} of {}",
        out.len(),
        input.len()
    );
    // …and it must be the processed (noise-reduced) stream, not a raw copy.
    let differs = out
        .iter()
        .zip(&input)
        .skip(2 * FMIF_FFT)
        .filter(|(o, i)| !fmif_close(**o, **i))
        .count();
    assert!(
        differs > out.len() / 2,
        "output looks like raw passthrough (only {differs} samples differ)"
    );
}
