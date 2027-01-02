//! The same comparison in the noise of a real receiver. Give it a recording
//! of this app: 32-bit float stereo IQ at 2.5 MS/s, at least 10 s of it.
//!
//! ```text
//! SDR_CLUSTER_IQ=/path/to/iq.wav cargo test --release -p sdr-scanner \
//!   --test cluster_wide capture -- --ignored --nocapture
//! ```
//!
//! The narrow window is made by shifting the recording, as if the receiver
//! had been tuned there. Its filters keep their place, so both windows get
//! the same signal and the same noise.
//!
//! In one recording of an Airspy R2 the wide window needed about 1 dB more.
//! Against a narrow window of twice the width it was 0.25 dB. The difference
//! is in the narrow one: its decimator weakens the noise near its edges, and
//! a channel looks stronger beside it.
use super::*;
use std::thread;

/// The frequency response of the receiver that made the recording, in dB at
/// kHz from its center, for the carrier that is added. Straight lines between
/// the measured points.
const RESPONSE: [(i32, f64); 9] = [
    (-900, -8.0),
    (-800, -2.5),
    (-700, 0.0),
    (0, 0.0),
    (500, 0.0),
    (600, 1.5),
    (700, 0.0),
    (800, -6.0),
    (825, -9.0),
];
const OFFSETS: [i32; 9] = [
    0, -350_000, 350_000, -600_000, 600_000, -690_000, 690_000, -825_000, 825_000,
];
/// The even part of the capture, without half a channel.
const EVEN: i32 = 700_000 - HALF_CHANNEL;
const RASTER: i32 = 25_000;
/// From one raster to the next, for channels between those of the first.
const RASTER_SHIFT: usize = 6_250;
const STEPS_PER_DB: i32 = 4;
const SEGMENTS: usize = 15;
const SEGMENT_MS: usize = 300;
const WORSE_DB: f64 = 1.5;
/// Looks of the two windows that are this close tell of the same signal.
const TOGETHER: usize = 8;
/// In samples. A look comes every 25,000.
const STARTS: [usize; 2] = [0, 12_500];
const PIECE_MS: usize = 3_300;

fn recording() -> Vec<Complex> {
    let path = std::env::var_os("SDR_CLUSTER_IQ").expect("SDR_CLUSTER_IQ names a recording");
    let bytes = std::fs::read(path).expect("a readable recording");
    let word = |at: usize| {
        let bytes = bytes[at..at + 4].try_into().expect("four bytes");
        u32::from_le_bytes(bytes)
    };
    let mut at = 12;
    while &bytes[at..at + 4] != b"data" {
        if &bytes[at..at + 4] == b"fmt " {
            let float_stereo = 3 | 2 << 16;
            assert_eq!((word(at + 8), word(at + 12)), (float_stereo, CAPTURE));
        }
        at += 8 + word(at + 4) as usize;
    }
    let floats = bytes[at + 8..].as_chunks::<4>().0;
    let pairs = floats.as_chunks::<2>().0;
    let value = |bytes| f32::from_le_bytes(bytes);
    pairs
        .iter()
        .map(|&[i, q]| Complex::new(value(i), value(q)))
        .collect()
}

/// A window of `ratio`, tuned to `tuned` from the center of the recording.
struct Window {
    ratio: u32,
    tuned: i32,
    /// From the center of the recording.
    channels: Vec<i32>,
}

impl Window {
    fn wide(channels: Vec<i32>) -> Self {
        Self {
            ratio: WIDE,
            tuned: 0,
            channels,
        }
    }

    fn narrow(channel: i32) -> Self {
        Self {
            ratio: NARROW,
            tuned: channel - NEAR,
            channels: vec![channel],
        }
    }

    /// Which looks nominate each channel.
    fn looks(&self, iq: &[Complex]) -> Vec<Vec<bool>> {
        let shift = |(sample, n): (&Complex, u32)| {
            let turns = f64::from(-self.tuned) * f64::from(n) / f64::from(CAPTURE);
            *sample * signal::carrier(TAU * turns.fract())
        };
        let shifted: Vec<_>;
        let iq = if self.tuned == 0 {
            iq
        } else {
            shifted = iq.iter().zip(0..).map(shift).collect();
            &shifted
        };
        let channels: Vec<_> = self
            .channels
            .iter()
            .map(|&hz| channel("watched", hz - self.tuned))
            .collect();
        let all = window(channels.len());
        let mut detector =
            ClusterDetector::new(&channels, &all, CENTER, rate(self.ratio)).expect("references");
        let mut looks = vec![Vec::new(); channels.len()];
        let count = |_, activity: &[sdr_scanner::cluster::ChannelActivity]| {
            for (looks, channel) in looks.iter_mut().zip(activity) {
                looks.push(channel.candidate);
            }
        };
        detector
            .push(&decimated(iq, self.ratio), count)
            .expect("IQ");
        looks
    }
}

/// Run `work` on all `items`, each core with its share, in their order.
fn spread<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let share = items.len().div_ceil(cores).max(1);
    thread::scope(|scope| {
        let parts: Vec<_> = items
            .chunks(share)
            .map(|part| scope.spawn(|| part.iter().map(&work).collect::<Vec<_>>()))
            .collect();
        let join = |part: thread::ScopedJoinHandle<'_, _>| part.join().expect("a worker");
        parts.into_iter().flat_map(join).collect()
    })
}

fn response(offset: i32) -> f64 {
    let khz = f64::from(offset) / 1_000.0;
    let pair = RESPONSE
        .windows(2)
        .find(|pair| (pair[0].0..=pair[1].0).contains(&(offset / 1_000)))
        .expect("a measured offset");
    let (from, to) = (pair[0], pair[1]);
    let part = (khz - f64::from(from.0)) / f64::from(to.0 - from.0);
    from.1 + part * (to.1 - from.1)
}

/// The weakest level in dB of full scale, before the filters of the receiver,
/// at which at least half of the looks find a call on the first channel.
/// None if something else is there already.
fn weakest(segment: &[Complex], window: &Window) -> Option<f64> {
    let offset = window.channels[0];
    let found = |step: i32| {
        let level = f64::from(step) / f64::from(STEPS_PER_DB);
        let amplitude = format!("{}", 10_f64.powf((level + response(offset)) / 20.0));
        let mut iq = segment.to_vec();
        add_call(&mut iq, 0, offset, amplitude.parse().expect("a level"));
        let looks = &window.looks(&iq)[0];
        2 * looks.iter().filter(|&&found| found).count() >= looks.len()
    };
    let (mut missed, mut heard) = (-130 * STEPS_PER_DB, -30 * STEPS_PER_DB);
    if found(missed) {
        return None;
    }
    assert!(found(heard), "a strong call at {offset}");
    while heard - missed > 1 {
        let step = i32::midpoint(missed, heard);
        if found(step) {
            heard = step;
        } else {
            missed = step;
        }
    }
    Some(f64::from(heard) / f64::from(STEPS_PER_DB))
}

fn median(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut values: Vec<_> = values.into_iter().collect();
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// The channels of a list on a raster, `offset` first.
fn crowd(offset: i32) -> Vec<i32> {
    let others = (-60..=60)
        .filter(|&n| n != 0)
        .map(|n| offset + n * RASTER)
        .filter(|hz| hz.abs() <= EVEN);
    std::iter::once(offset).chain(others).collect()
}

#[test]
#[ignore = "needs a recording of a receiver in SDR_CLUSTER_IQ, in a release build"]
fn a_weak_call_in_real_noise_is_found_as_well_in_a_wide_window() {
    let recording = recording();
    let step = (recording.len() - SEGMENT_MS * MS) / (SEGMENTS - 1);
    let work: Vec<_> = OFFSETS
        .into_iter()
        .flat_map(|offset| (0..SEGMENTS).map(move |n| (offset, n * step)))
        .collect();
    let found = spread(&work, |&(offset, start)| {
        let segment = &recording[start..start + SEGMENT_MS * MS];
        Some([
            weakest(segment, &Window::narrow(offset))?,
            weakest(segment, &Window::wide(vec![offset]))?,
            weakest(segment, &Window::wide(crowd(offset)))?,
        ])
    });
    eprintln!("offset kHz | segments | narrow dBFS | wide, and in a full list: dB more");
    let mut worst = f64::NEG_INFINITY;
    for (offset, found) in OFFSETS.into_iter().zip(found.chunks(SEGMENTS)) {
        let found: Vec<_> = found.iter().flatten().collect();
        assert!(!found.is_empty(), "{offset} is never free");
        let more = |n: usize| median(found.iter().map(|levels| levels[n] - levels[0]));
        let (single, full) = (more(1), more(2));
        eprintln!(
            "{:10} | {:8} | {:11.2} | {single:+.2} {full:+.2}",
            offset / 1_000,
            found.len(),
            median(found.iter().map(|levels| levels[0])),
        );
        // The planner keeps the center of a window off its channels.
        if offset != 0 && offset.abs() <= EVEN {
            worst = worst.max(single).max(full);
        }
    }
    assert!(worst <= WORSE_DB, "{worst:.2} dB worse");
}

/// The nominations of one channel for captures that begin at each of `STARTS`.
type Starts = Vec<Vec<bool>>;

/// The looks of each channel over all pieces.
fn joined(pieces: &[Vec<Vec<bool>>]) -> Vec<Vec<bool>> {
    (0..pieces[0].len())
        .map(|n| pieces.iter().flat_map(|looks| looks[n].clone()).collect())
        .collect()
}

/// A change of `candidate` to true counts once, however long it lasts, and
/// `alone` if no look of the `others` has one at about that time.
fn nominated(these: &Starts, others: &Starts) -> [usize; 2] {
    let (mut all, mut alone) = (0, 0);
    for looks in these {
        let mut from = 0_usize;
        for run in looks.chunk_by(|a, b| a == b) {
            if run[0] {
                let near = from.saturating_sub(TOGETHER)..from + run.len() + TOGETHER;
                let near = |other: &Vec<bool>| {
                    let other = other.iter().take(near.end).skip(near.start);
                    other.into_iter().any(|&found| found)
                };
                all += 1;
                alone += usize::from(!others.iter().any(near));
            }
            from += run.len();
        }
    }
    [all, alone]
}

#[test]
fn a_nomination_is_alone_if_no_other_is_within_reach_on_either_side() {
    const LOOKS: usize = 40;
    let one = |from: usize, to: usize| vec![(0..LOOKS).map(|n| (from..to).contains(&n)).collect()];
    for (from, to) in [(0, 3), (2, 5), (20, 23), (37, 40)] {
        let these = one(from, to);
        for n in 0..LOOKS {
            let together = n + TOGETHER >= from && n < to + TOGETHER;
            let alone = usize::from(!together);
            assert_eq!(nominated(&these, &one(n, n + 1)), [1, alone], "{from} {n}");
        }
    }
}

/// Most nominations are of real signals. A false one is in one of the two
/// windows alone. A short burst can fall between the looks of either, so
/// both also start half a look later, and count as one.
#[test]
#[ignore = "needs a recording of a receiver in SDR_CLUSTER_IQ, in a release build"]
fn real_noise_opens_no_more_channels_in_a_wide_window() {
    let recording = recording();
    // Pieces, as each worker of the narrow windows has a copy of its own.
    let pieces = STARTS.map(|start| recording[start..].chunks(PIECE_MS * MS).collect::<Vec<_>>());
    let mut totals = [[0; 2]; 2];
    let mut watched = 0;
    for first in (0..RASTER).step_by(RASTER_SHIFT) {
        // None at the center, which the planner keeps free.
        let raster: Vec<_> = (-60..60)
            .map(|n| n * RASTER + first)
            .filter(|hz| (HALF_CHANNEL..=EVEN).contains(&hz.abs()))
            .collect();
        watched += raster.len();
        let all = Window::wide(raster.clone());
        let wide = pieces
            .each_ref()
            .map(|p| joined(&spread(p, |iq| all.looks(iq))));
        let narrow = spread(&raster, |&offset| {
            let one = Window::narrow(offset);
            let looks = |p: &Vec<&[Complex]>| {
                joined(&p.iter().map(|iq| one.looks(iq)).collect::<Vec<_>>()).remove(0)
            };
            pieces.iter().map(looks).collect::<Starts>()
        });
        for (n, narrow) in narrow.iter().enumerate() {
            let wide: Starts = wide.iter().map(|channels| channels[n].clone()).collect();
            for (total, [all, alone]) in totals
                .iter_mut()
                .zip([nominated(narrow, &wide), nominated(&wide, narrow)])
            {
                total[0] += all;
                total[1] += alone;
            }
        }
    }
    let [narrow, wide] = totals;
    eprintln!("{watched} channels, {} starts", STARTS.len());
    eprintln!(
        "narrow: {} nominations, {} in it alone",
        narrow[0], narrow[1]
    );
    eprintln!("wide: {} nominations, {} in it alone", wide[0], wide[1]);
    assert!(
        wide[1] <= narrow[1],
        "more false nominations in a wide window"
    );
}
