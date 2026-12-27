# Cluster and Sequential scan on Linux

In the [#888](https://github.com/jasonherald/rtl-sdr/issues/888) replay, Cluster reached a sustained call on the **third bookmark** sooner at all 13 rates. Sequential reached the **second bookmark** sooner at 12 rates and tied at 250 kS/s. A call starting 80 ms into a scan favors some positions in the rotation. Changing the onset, dwell or number of windows can change the result.

## Reproduce the comparison

Run the two synthetic benchmarks from the workspace root. They keep the speaker offline and the display FFT off, and use no speech recognition worker, USB receiver or saved configuration. The command explicitly skips the separate hardware check.

```sh
cargo test --release --locked -p sdr-core --lib --features sdr-transcription/whisper-cpu \
  controller::tests::cluster::comparison:: -- --ignored --skip airspy_dwell --nocapture --test-threads=1
```

The `scan,` rows give the receiver profile, input rate in Hz, mode, scenario, tune count, CPU percent, real-time multiple, time to first audible block in ms and owner frequency in Hz. A missing hit prints `none` with an empty owner. The regular suite exercises the source, error paths, measurement output and representative scans. Timing is reported without a machine-specific pass threshold.

The replay starts at a manual NFM tune near 146 MHz. It feeds continuous sample time through the real controller, frontend, channel filters, gates and speaker mute. The source selects a precomputed frequency translation on each tune. Tunes have no USB delay and the synthetic source drops no IQ. We check the input sample count and count tune requests through the last read, excluding cleanup.

Each case lasts 520 ms, with 100 ms dwell, 50 ms hang, manual squelch at −40 dB and automatic decimation unless specified. A 1 kHz modulation with 1.5 kHz deviation and a 100 Hz sub-tone starts at 80 ms. The transmitter stays on until the end except for the short burst. The IQ and low-level noise repeat every 20 ms. These controlled signals exercise detector behavior without modeling the full range of speech or interference.

- **Call** uses two bookmarks 25 kHz apart with 12.5 kHz filters. The second transmits. Sequential tuned twice, Cluster once.
- **Third** adds a quiet middle bookmark and uses 12 kHz filters. The manual center sits between passbands. Sequential tuned three times, Cluster once.
- **Overlap** starts both carriers together. Both modes played the first, stronger bookmark at all rates. Each mode has one speaker.
- **Short** puts a 70 ms burst on the second bookmark. Both modes missed it at every rate. Sequential was still visiting the first bookmark for most of the burst. Cluster requires a provisional carrier seen during settling to persist through 30 ms of settling and 100 ms of confirmation.
- **WrongTone**, **Noise** and **Neighbor** produced no audible hits in either mode. These test a 123 Hz tone requirement against a 100 Hz transmission, low-level noise alone and a strong carrier 25 kHz beyond the upper channel.

## Results by input rate

Linux, AMD Ryzen 9 PRO 8945HS, Rust 1.101.0, release build, 27 December 2026. Values in each pair are **Sequential / Cluster**. The measurements are medians of five runs. Tune count, first-audio timing and first owner matched in every repetition.

Time to first audio runs from RF onset to the end of the first input read producing post-mute PCM above 0.001 in either channel. It includes read granularity of up to 16,384 IQ pairs (65.5 ms at 250 kS/s) and excludes playback-device latency. CPU is Linux test-thread runtime from `/proc/thread-self/schedstat` divided by signal duration, as a percentage of one core. Real-time multiple is signal duration divided by elapsed wall time. Both include scan start and exclude signal generation, device setup and final stop.

| Profile | MS/s | Call (ms) | Third (ms) | Third CPU (%) | Third speed (×) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Airspy | 2.5 | 90.39 / 162.48 | 221.47 / 162.48 | 4.41 / 3.45 | 22.79 / 28.6 |
| Airspy | 10 | 83.84 / 157.57 | 214.91 / 157.57 | 6.89 / 6.13 | 14.45 / 16.22 |
| RTL-SDR | 0.25 | 182.14 / 182.14 | 313.22 / 182.14 | 3.23 / 2.28 | 30.53 / 43.76 |
| RTL-SDR | 1.024 | 112.00 / 160.00 | 256.00 / 160.00 | 3.56 / 2.68 | 28.45 / 37.29 |
| RTL-SDR | 1.536 | 101.33 / 165.33 | 240.00 / 165.33 | 4.21 / 3.26 | 24.17 / 30.87 |
| RTL-SDR | 1.792 | 102.86 / 157.71 | 240.00 / 157.71 | 3.79 / 2.87 | 25.95 / 33.22 |
| RTL-SDR | 1.92 | 99.20 / 158.93 | 235.73 / 158.93 | 3.83 / 2.88 | 25.83 / 33.31 |
| RTL-SDR | 2.048 | 96.00 / 160.00 | 232.00 / 160.00 | 4.02 / 3.07 | 24.97 / 32.1 |
| RTL-SDR | 2.16 | 94.46 / 162.73 | 230.99 / 162.73 | 4.21 / 3.26 | 23.1 / 30.97 |
| RTL-SDR | 2.4 | 97.49 / 158.93 | 234.03 / 158.93 | 4.21 / 3.26 | 23.44 / 29.76 |
| RTL-SDR | 2.56 | 92.80 / 156.80 | 227.20 / 156.80 | 4.41 / 3.45 | 22.52 / 28.25 |
| RTL-SDR | 2.88 | 90.67 / 158.93 | 221.51 / 158.93 | 4.6 / 3.78 | 21.65 / 26.58 |
| RTL-SDR | 3.2 | 88.96 / 155.52 | 222.08 / 155.52 | 3.83 / 3.06 | 25.75 / 32.62 |

## Does channel analysis need more cores?

The **Wide** cases hold decimation at 1, with one 12.5 kHz channel every 25 kHz, symmetric around the manual center. Only the channel 12.5 kHz above center transmits. Every run used one tune. CPU is the median percentage of one core needed to process the signal in real time.

| Airspy profile | 2 channels | 8 channels | 32 channels | 64 channels | First audio at all counts | 64-channel speed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 2.5 MS/s | 4.85% | 4.79% | 4.79% | 4.91% | 162.48 ms | 19.95× |
| 10 MS/s | 12.71% | 12.69% | 12.82% | 13.02% | 157.57 ms | 7.70× |

The [detector](../../crates/sdr-scanner/src/cluster/detector.rs) computes one FFT and a cumulative power table per interval. Each channel reads from that table. Increasing the number of watched channels had little effect here. This measures one active caller and a single audio path. It does not estimate the cost of parallel demodulators or speech recognizers.

## Live Airspy check

A separate receive-only check used the two rates reported by a connected Airspy, bias-T off, no recording and no speaker output. The controller harness used 300 ms of warm-up IQ before each approximately 2.5 s observation. Squelch was disabled for repeatable dwell-only rotation. The two nearby bookmarks were 145.9875 and 146.0125 MHz. The wider list added 150 MHz, requiring a second window. Each mode began at 146 MHz with automatic decimation and the display FFT off.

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

In the [polling baseline](https://github.com/jasonherald/rtl-sdr/pull/1130), the controller yielded and retried on an empty queue. The [Airspy adapter](../../crates/sdr-source-airspy/src/rx.rs) now waits up to 10 ms for the next block and wakes as soon as it arrives. The callback can keep delivering blocks without waiting for the controller. The controller checks for commands between reads and samples loss counters on delivery, on idle status ticks and at shutdown. All 190 replay cases matched the baseline on tune count, first audio and channel selection, including the missed 70 ms bursts.

Live voice timing and RTL-SDR hardware remain unverified. A controlled RF source with a known onset would let us compare the full receiver paths, particularly for short transmissions and calls starting at different points in the rotation.
