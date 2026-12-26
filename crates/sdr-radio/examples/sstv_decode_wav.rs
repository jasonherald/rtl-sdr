//! Replay SDR-RS float WAV recordings without a receiver or display.
//!
//! `cargo run --release -p sdr-radio --example sstv_decode_wav -- [--robot36] OUT WAV...`
//!
//! Every file starts a fresh receiver. With --robot36, seed the same
//! fallback the app remembers after a confirmed Robot 36 header.

use std::collections::HashSet;
use std::error::Error;
use std::io::Write;
use std::path::{Path, PathBuf};

use hound::{SampleFormat, WavReader};
use image::{ImageEncoder, codecs::png::PngEncoder};
use sdr_radio::sstv_decoder::{new_decoder, write_decoded_line};
use sdr_radio::sstv_image::{SstvImage, SstvImageHandle};
use slowrx::{SstvDecoder, SstvEvent, SstvMode};

const BLOCK: usize = 2048;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Default, Debug)]
struct Counts {
    vis: u64,
    unknown: u64,
    fallback: u64,
    sync: u64,
    lines: u64,
    partial_lines: u64,
    complete: u64,
    rejected: u64,
}

struct Replay<'a> {
    decoder: SstvDecoder,
    image: SstvImageHandle,
    counts: Counts,
    output: &'a Path,
    pending: u64,
    files: u64,
}

impl<'a> Replay<'a> {
    fn new(rate: u32, fallback: Option<SstvMode>, output: &'a Path) -> Result<Self> {
        Ok(Self {
            decoder: new_decoder(rate, fallback)?,
            image: SstvImage::new().handle(),
            counts: Counts::default(),
            output,
            pending: 0,
            files: 0,
        })
    }

    fn process(&mut self, mono: &[f32]) -> Result<()> {
        for event in self.decoder.process(mono) {
            self.event(event)?;
        }
        Ok(())
    }

    fn event(&mut self, event: SstvEvent) -> Result<()> {
        match event {
            SstvEvent::VisDetected { mode, .. } => {
                self.finish_partial()?;
                self.counts.vis += 1;
                self.decoder.set_fallback_mode(Some(mode));
            }
            SstvEvent::UnknownVis { .. } => self.counts.unknown += 1,
            SstvEvent::VisFallback { .. } => {
                self.finish_partial()?;
                self.counts.fallback += 1;
            }
            SstvEvent::SyncStart { .. } => {
                self.finish_partial()?;
                self.counts.sync += 1;
            }
            SstvEvent::LineDecoded {
                mode,
                line_index,
                pixels,
            } => {
                write_decoded_line(&self.image, mode, line_index, &pixels);
                self.counts.lines += 1;
                self.pending += 1;
            }
            SstvEvent::ImageComplete {
                sync_quality,
                partial,
                ..
            } => {
                if sync_quality.looks_like_noise() {
                    self.counts.rejected += 1;
                    self.image.discard_in_flight();
                    self.pending = 0;
                } else if partial {
                    self.finish_partial()?;
                } else {
                    self.save("complete")?;
                    self.counts.complete += 1;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish_partial(&mut self) -> Result<()> {
        if self.pending > 0 {
            self.counts.partial_lines += self.pending;
            self.save("partial")?;
        }
        Ok(())
    }

    fn save(&mut self, kind: &str) -> Result<()> {
        // Snapshot only received rows, so EOF fragments are visibly cropped.
        let snap = self.image.snapshot().ok_or("completion without any rows")?;
        if self.files == 0 {
            // Reserve this recording's folder only when it has a frame.
            if let Some(root) = self.output.parent() {
                std::fs::create_dir_all(root)?;
            }
            std::fs::create_dir(self.output)?;
        }
        let path = self.output.join(format!("{:03}-{kind}.png", self.files));
        // SSTV frames have bounded dimensions. Finish the PNG in memory
        // so even a disk error on the final chunk is reported by write_all.
        let mut encoded = Vec::new();
        PngEncoder::new(&mut encoded).write_image(
            snap.pixels.as_flattened(),
            snap.width,
            snap.lines_written,
            image::ExtendedColorType::Rgb8,
        )?;
        let mut png = tempfile::NamedTempFile::new_in(self.output)?;
        png.write_all(&encoded)?;
        png.persist_noclobber(&path)?;
        self.files += 1;
        self.pending = 0;
        self.image.discard_in_flight();
        Ok(())
    }
}

fn decode(input: &Path, output: &Path, fallback: Option<SstvMode>) -> Result<(f64, Counts)> {
    let mut reader = WavReader::open(input)?;
    let spec = reader.spec();
    if !matches!(spec.channels, 1 | 2)
        || spec.sample_format != SampleFormat::Float
        || spec.bits_per_sample != 32
    {
        return Err("expected mono or stereo 32-bit float audio WAV".into());
    }
    let mut replay = Replay::new(spec.sample_rate, fallback, output)?;
    let seconds = f64::from(reader.duration()) / f64::from(spec.sample_rate);
    let mut samples = reader.samples::<f32>();
    let mut mono = Vec::with_capacity(BLOCK);
    while let Some(left) = samples.next() {
        let left = left?;
        let sample = if spec.channels == 2 {
            f32::midpoint(left, samples.next().ok_or("incomplete stereo pair")??)
        } else {
            left
        };
        if !sample.is_finite() {
            return Err("non-finite WAV sample".into());
        }
        mono.push(sample);
        if mono.len() == BLOCK {
            replay.process(&mono)?;
            mono.clear();
        }
    }
    if !mono.is_empty() {
        replay.process(&mono)?;
    }
    replay.finish_partial()?;
    Ok((seconds, replay.counts))
}

fn command() -> clap::Command {
    clap::Command::new("sstv_decode_wav")
        .about("Replay SDR-RS float audio WAVs and save recovered SSTV images")
        .arg(clap::arg!(--robot36 "Seed lost-header recovery with Robot 36"))
        .arg(
            clap::arg!(<OUT_DIR> "Directory for recovered PNGs")
                .value_parser(clap::value_parser!(PathBuf)),
        )
        .arg(
            clap::arg!(<WAV> ... "One or more mono or stereo audio WAVs")
                .value_parser(clap::value_parser!(PathBuf)),
        )
}

// Validate the whole batch before writing even the first recording.
fn plan_inputs<'a>(
    root: &Path,
    inputs: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<Vec<(&'a Path, PathBuf)>> {
    let mut stems = HashSet::new();
    let mut plan = Vec::new();
    for path in inputs {
        let stem = path.file_stem().ok_or("missing WAV filename")?;
        if !stems.insert(stem) {
            return Err(format!("duplicate WAV filename stem for {}", path.display()).into());
        }
        let dir = root.join(stem);
        if dir.try_exists()? {
            return Err(format!("output directory already exists at {}", dir.display()).into());
        }
        plan.push((path.as_path(), dir));
    }
    Ok(plan)
}

fn main() -> Result<()> {
    let args = command().get_matches();
    let fallback = args.get_flag("robot36").then_some(SstvMode::Robot36);
    let root = args
        .get_one::<PathBuf>("OUT_DIR")
        .ok_or("missing output path")?;
    let inputs = args
        .get_many::<PathBuf>("WAV")
        .ok_or("missing input files")?;
    let plan = plan_inputs(root, inputs)?;
    println!(
        "file\tseconds\tvis\tunknown\tfallback\tsync\tlines\tpartial_lines\tcomplete\trejected"
    );
    for (path, dir) in plan {
        let (seconds, c) =
            decode(path, &dir, fallback).map_err(|e| format!("{}: {e}", path.display()))?;
        println!(
            "{}\t{seconds:.2}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            path.display(),
            c.vis,
            c.unknown,
            c.fallback,
            c.sync,
            c.lines,
            c.partial_lines,
            c.complete,
            c.rejected
        );
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "sstv_decode_wav/tests.rs"]
mod tests;
