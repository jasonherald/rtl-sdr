# Cluster and Sequential scan on Linux

In the [#888](https://github.com/jasonherald/rtl-sdr/issues/888) replay, Cluster reached sustained calls on the **second and third bookmarks** sooner than Sequential at all 13 input rates. Cluster also caught the **70 ms transmission** at every rate. Both modes stayed silent for the 30 ms burst. A call starting 80 ms into a scan favors some positions in the rotation. Changing the onset, dwell or number of windows can change the result.

## Range Search on the same signals

The [Range Search acceptance report](range-search-acceptance.md) extends this comparison to the third mode, varying the onset, waterfall FFT and channel grid. It separates misses inside a receiver window from time spent elsewhere. The live measurements include 801-center sweeps and return to the manual tune on both local receivers.

## Reproduce the comparison

Run the synthetic benchmarks from the workspace root. They keep the speaker offline and the display FFT off, and use no speech recognition worker, USB receiver or saved configuration. The command skips both live checks and the separate Range Search matrices.

```sh
cargo test --release --locked -p sdr-core --lib --features sdr-transcription/whisper-cpu \
  controller::tests::cluster::comparison:: -- --ignored --skip ::live:: --skip ::comparison::range:: --nocapture --test-threads=1
```

The `scan,` rows give the receiver profile, input rate in Hz, mode, scenario, tune count, CPU percent, real-time multiple, time to first audible block in ms and owner frequency in Hz. A missing hit prints `none` with an empty owner. The `short,` rows give the profile, rate and number of Cluster stereo frames above the audio threshold for the 70 ms case. The regular suite exercises the source, error paths, measurement output and representative scans. Timing is reported without a machine-specific pass threshold.

The replay starts at a manual NFM tune near 146 MHz. It feeds continuous sample time through the real controller, frontend, channel filters, gates and speaker mute. The source selects a precomputed frequency translation on each tune. Tunes have no USB delay and the synthetic source drops no IQ. We check the input sample count and count tune requests through the last read, excluding cleanup.

Each case lasts 520 ms, with 100 ms dwell, 50 ms hang, manual squelch at −40 dB and automatic decimation unless specified. A 1 kHz modulation with 1.5 kHz deviation and a 100 Hz sub-tone starts at 80 ms. The transmitter stays on until the end except for the two short bursts. The IQ and low-level noise repeat every 20 ms. These controlled signals exercise detector behavior without modeling the full range of speech or interference.

- **Call** uses two bookmarks 25 kHz apart with 12.5 kHz filters. The second transmits. Sequential tuned twice, Cluster once.
- **Third** adds a quiet middle bookmark and uses 12 kHz filters. The manual center sits between passbands. Sequential tuned three times, Cluster once.
- **Overlap** starts both carriers together. Both modes played the first, stronger bookmark at all rates. Each mode has one speaker.
- **Short** puts a 70 ms burst on the second bookmark. Sequential missed it while visiting the first bookmark. Cluster delivered 2,792–2,824 stereo frames above threshold at 48 kHz (58.2–58.8 ms). That count can include filter decay and does not measure speech intelligibility.
- **Blip** shortens the same burst to 30 ms. Neither mode played it.
- **WrongTone**, **Noise** and **Neighbor** produced no audible hits in either mode. These test a 123 Hz tone requirement against a 100 Hz transmission, low-level noise alone and a strong carrier 25 kHz beyond the upper channel.

### How Cluster verifies a new call

With manual squelch and no current owner, Cluster looks for three quiet observations followed by two above the opening threshold. On an ordinary NFM channel it then checks for four consecutive intervals of sustained RF and open receiver squelch. The first three intervals cover the 30 ms settling time. The fourth confirms the call. Only then does Cluster release the buffered audio in order to the speaker and transcript. An interrupted check produces silence.

Carriers already present on arrival, automatic squelch, CTCSS, voice gates, longer FFT intervals and priority interruptions retain standard verification. A provisional carrier in that path must persist for 100 ms after settling. The [previous replay](https://github.com/jasonherald/rtl-sdr/pull/1131) missed the 70 ms burst at every rate. For sustained calls the two Airspy profiles now reach first audio in 57.63 ms, down from 162.48 ms at 2.5 MS/s and 157.57 ms at 10 MS/s.

## Results by input rate

Linux, AMD Ryzen 9 PRO 8945HS, Rust 1.101.0, release build, 27 December 2026. Values in each pair are **Sequential / Cluster**. The measurements are medians of five runs. Tune count, first-audio timing and first owner matched in every repetition.

Time to first audio runs from RF onset to the end of the first input read producing post-mute PCM above 0.001 in either channel. It includes read granularity of up to 16,384 IQ pairs (65.5 ms at 250 kS/s) and excludes playback-device latency. CPU is Linux test-thread runtime from `/proc/thread-self/schedstat` divided by signal duration, as a percentage of one core. Real-time multiple is signal duration divided by elapsed wall time. Both include scan start and exclude signal generation, device setup and final stop.

| Profile | MS/s | Call (ms) | Third (ms) | Third CPU (%) | Third speed (×) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Airspy | 2.5 | 90.39 / 57.63 | 221.47 / 57.63 | 4.40 / 3.45 | 22.55 / 28.71 |
| Airspy | 10 | 83.84 / 57.63 | 214.91 / 57.63 | 6.89 / 5.94 | 14.49 / 16.96 |
| RTL-SDR | 0.25 | 182.14 / 116.61 | 313.22 / 116.61 | 3.07 / 2.26 | 31.45 / 43.44 |
| RTL-SDR | 1.024 | 112.00 / 64.00 | 256.00 / 64.00 | 3.63 / 2.67 | 26.92 / 36.93 |
| RTL-SDR | 1.536 | 101.33 / 58.67 | 240.00 / 58.67 | 4.21 / 3.26 | 23.91 / 30.74 |
| RTL-SDR | 1.792 | 102.86 / 57.14 | 240.00 / 57.14 | 3.83 / 3.06 | 25.51 / 33.24 |
| RTL-SDR | 1.92 | 99.20 / 56.53 | 235.73 / 56.53 | 4.02 / 3.04 | 24.99 / 32.97 |
| RTL-SDR | 2.048 | 96.00 / 56.00 | 232.00 / 56.00 | 4.02 / 3.25 | 24.74 / 31.39 |
| RTL-SDR | 2.16 | 94.46 / 64.12 | 230.99 / 64.12 | 4.03 / 3.23 | 24.63 / 31.42 |
| RTL-SDR | 2.4 | 97.49 / 63.36 | 234.03 / 63.36 | 4.41 / 3.45 | 22.20 / 29.54 |
| RTL-SDR | 2.56 | 92.80 / 60.80 | 227.20 / 60.80 | 4.41 / 3.45 | 22.51 / 28.61 |
| RTL-SDR | 2.88 | 90.67 / 56.53 | 221.51 / 56.53 | 4.76 / 3.82 | 21.44 / 27.02 |
| RTL-SDR | 3.2 | 88.96 / 58.24 | 222.08 / 58.24 | 4.01 / 3.07 | 25.13 / 32.43 |

These cases ran before #1258. Cluster then took the decimation of the manual mode. It now always works at the receiver's full rate, as the **Wide** cases below do, and puts the decimation back when it ends. [cluster_cost.rs](../../crates/sdr-scanner/tests/cluster_cost.rs) has the cost at each decimation. Sequential and Range Search still use the decimation they find.

## Does channel analysis need more cores?

The **Wide** cases hold decimation at 1, with one 12.5 kHz channel every 25 kHz, symmetric around the manual center. Only the channel 12.5 kHz above center transmits. Every run used one tune. CPU is the median percentage of one core needed to process the signal in real time.

| Airspy profile | 2 channels | 8 channels | 32 channels | 64 channels | First audio at all counts | 64-channel speed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 2.5 MS/s | 4.97% | 4.95% | 4.79% | 4.96% | 57.63 ms | 20.16× |
| 10 MS/s | 13.41% | 12.52% | 12.39% | 12.55% | 57.63 ms | 7.93× |

The [detector](../../crates/sdr-scanner/src/cluster/detector.rs) computes one FFT and a cumulative power table per interval. Each channel reads from that table. Increasing the number of watched channels had little effect here. This measures one active caller and a single audio path. It does not estimate the cost of parallel demodulators or speech recognizers.

## Range Search detector feasibility

The [#1135](https://github.com/jasonherald/rtl-sdr/issues/1135) fixture packs 64 NFM filters, each 12.5 kHz wide, into one window. At 2.5 MS/s with 250 kHz guards the filters fit at both 25 kHz and 12.5 kHz spacing. On [the original revision](https://github.com/jasonherald/rtl-sdr/commit/fc9f58a70b2f178527f70598c92b03ac8c54b902), the detector ran out of local noise references at index 6 in the tighter layout.

### Window planning rules

- Use the confirmed complex rate after decimation and validate the proposed center with `ClusterDetector::new`. A geometric fit alone cannot guarantee enough clean reference spectrum. Replan with fewer channels or a different legal center on `InsufficientReference`. No channel may silently disappear.
- The [band planner](../../crates/sdr-scanner/src/cluster/detector/band.rs) excludes all planned passbands plus four FFT bins on each edge. It prefers at least four nearby strips of eight unused bins each. A strip must fit completely. Filters with equal width and a nonnegative gap smaller than 16 bins have too little room for a guarded strip between them.
- For such neighbors only, a channel short of local references may use the closest **equal number** of unused strips on either side, at least four and at most twelve per side. A fully covered capture fails. Reference quality can still vary across a wide band.
- For closely spaced filters, compare three overlapping half-width regions (left, middle and right). A region must carry over four times the power in the remainder of the channel. An offset call outside the middle region can qualify on either side when that half also carries over twice the power in the adjacent half-width across the edge. That check requires a fully sampled neighboring region.
- These tests distinguish off-center calls from signals split evenly across a boundary. A very wide signal, a strong neighbor or energy near a tie can still prevent a nomination. A rejected edge never counts toward the three quiet observations. After established quiet, the shared detector can recognize [one weak partial frame](range-search-acceptance.md#short-calls-near-an-fft-boundary) if both following observations locate the signal and exceed that frame’s power by more than 40 dB. The receiver still verifies squelch and selects a single speaker.

### Replay results

Run the release comparison above for scaling. The two normal test commands below include all 128 detector positions and the full controller sweep. Both use generated IQ. The detector fixture centers both grids symmetrically on 146 MHz. The controller puts the packed grid above that tune so it can retain the same center, with the sparse control straddling DC as in **Wide**. The replay uses temporary channel lists through the existing Cluster controller. Range controls and multi-window search are separate work.

```sh
cargo test --locked -p sdr-scanner --test dense_search
cargo test --locked -p sdr-core --lib --features sdr-transcription/whisper-cpu \
  controller::tests::cluster::comparison::grid::
```

| Check at 2.5 MS/s | Result |
| --- | --- |
| Single-channel detector trials, 64 per spacing | 128 correct nominations, 0 misses, 0 extra channel nominations |
| Controller sweep, 64 per spacing | 128 correct audible owners per run, 0 misses, 0 wrong owners |
| Packed detector with frequency error | 24 correct nominations at offsets of ±2, ±3, ±4 and ±5 kHz on the first, interior and last channels |
| Controller calls at ±4 and ±5 kHz offset | 4 correct audible owners, 0 wrong owners |
| Adjacent and halfway controller controls | 0 confirmed owners and 0 audible hits in 3 cases |

The separate detector tests cover quiet and changing noise, a louder noise floor near the middle of the band, DC, two simultaneous calls, weak and strong neighbors, ambiguous boundaries and stream resets. The fixtures do not establish a live false alarm rate.

The table compares **Wide** and **Dense** in the same five release runs on the Linux system above. Each 520 ms input used decimation 1 and the same active frequency 12.5 kHz above center. Every case used one tune and produced first audio at 57.63 ms. Percentages are medians of one test thread's CPU time relative to signal duration. Speed is the median real-time multiple at 64 channels.

| MS/s | Spacing (kHz) | 2 channels | 8 channels | 32 channels | 64 channels | 64-channel speed |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2.5 | 25 | 4.98% | 4.98% | 4.78% | 4.97% | 20.31× |
| 2.5 | 12.5 | 4.78% | 4.94% | 4.94% | 4.89% | 20.40× |
| 10 | 25 | 13.28% | 12.87% | 12.98% | 13.01% | 7.62× |
| 10 | 12.5 | 12.86% | 12.74% | 12.54% | 12.64% | 7.82× |

## Live Airspy check

This earlier check predates the short-call change. It measured dwell and polling with squelch disabled. The receive-only test used the two rates reported by a connected Airspy, bias-T off, no recording and no speaker output. The controller harness used 300 ms of warm-up IQ before each approximately 2.5 s observation. The two nearby bookmarks were 145.9875 and 146.0125 MHz. The wider list added 150 MHz, requiring a second window. Each mode began at 146 MHz with automatic decimation and the display FFT off.

To repeat this check on Linux, close the app and any other SDR software. Connect exactly one idle Airspy that can receive around 146 and 150 MHz without bias power. The manual test uses `lsusb`, `pgrep` and `fuser` to check availability. It requires an explicit opt-in, reads each rate reported by the receiver, forces bias-T off and releases the device when done. The output includes cumulative driver and bridge counters before and after each observation and after stop. No audio or IQ is saved.

```sh
SDR_COMPARE_AIRSPY=1 cargo test --release --locked -p sdr-core --lib --features sdr-transcription/whisper-cpu \
  controller::tests::cluster::comparison::live::airspy_dwell -- --exact --ignored --nocapture --test-threads=1
```

Each cell compares **polling / bounded wait** on the same receiver and driver (`libairspy-rs` 0.4.5). Each configuration ran once per version. Thread CPU is the time the thread running the controller spent on CPU divided by elapsed wall time, expressed as a percentage of one core. It excludes driver worker threads and the GUI.

| MS/s | List | Mode | Confirmed visits | Delivered IQ (%) | Thread CPU (%) |
| ---: | --- | --- | ---: | ---: | ---: |
| 2.5 | Nearby | Sequential | 14 / 14 | 67.90 / 67.82 | 95.60 / 3.89 |
| 2.5 | Nearby | Cluster | 1 / 1 | 99.88 / 99.85 | 99.70 / 2.17 |
| 2.5 | Wider | Sequential | 14 / 14 | 67.63 / 67.47 | 96.13 / 3.95 |
| 2.5 | Wider | Cluster | 13 / 12 | 65.70 / 65.51 | 96.96 / 1.98 |
| 10 | Nearby | Sequential | 16 / 16 | 83.03 / 82.95 | 95.65 / 7.47 |
| 10 | Nearby | Cluster | 1 / 1 | 99.81 / 99.76 | 99.23 / 5.18 |
| 10 | Wider | Sequential | 16 / 16 | 82.57 / 82.74 | 95.18 / 7.64 |
| 10 | Wider | Cluster | 16 / 16 | 83.56 / 83.43 | 95.47 / 5.09 |

Visits count confirmed channel or window announcements, including initial acquisition. A visit to the current center can reuse the existing tune. Delivered IQ is the number of pairs read divided by the nominal input rate times elapsed seconds. It includes time spent switching frequencies. **Driver and bridge loss counters stayed at zero**, including after stop. Time without samples during retuning still reduces coverage. Adding the distant bookmark removed most of the single-window benefit. The wider Cluster run at 2.5 MS/s recorded one fewer visit during the short observation.

In the [polling baseline](https://github.com/jasonherald/rtl-sdr/pull/1130), the controller yielded and retried on an empty queue. The [Airspy adapter](../../crates/sdr-source-airspy/src/rx.rs) now waits up to 10 ms for the next block and wakes as soon as it arrives. The callback can keep delivering blocks without waiting for the controller. The controller checks for commands between reads and samples loss counters on delivery, on idle status ticks and at shutdown. At the time of the polling change, all 190 replay cases matched the baseline on tune count, first audio and channel selection, including the missed 70 ms bursts.

Live voice timing and RTL-SDR hardware remain unverified. A controlled RF source with a known onset would let us compare the full receiver paths, particularly for short transmissions and calls starting at different points in the rotation.
