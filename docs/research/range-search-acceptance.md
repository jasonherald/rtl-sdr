# Range Search on Linux — receiver tests and limits

[Operator walkthrough](../../README.md#range-search-on-linux) · [Range Search epic #1133](https://github.com/jasonherald/rtl-sdr/issues/1133) · [Acceptance criteria #1144](https://github.com/jasonherald/rtl-sdr/issues/1144) · [Cluster methodology](cluster-scan-comparison.md)

**The choice of range and sample rate matters.** With 801 channels, the same RTL-SDR took about 63 seconds to revisit a channel at 250 kS/s and about one second at 3.2 MS/s in these runs. A smaller range can fit in a single receiver window and avoid the gap altogether. A busy channel, a failed probe, Hold or the reply delay can lengthen a sweep.

The controlled replay caught **460 of 460 calls at each onset**, 65 ms and 80 ms after tuning. All 460 matching 30 ms bursts stayed silent. The [early-call fix](https://github.com/jasonherald/rtl-sdr/issues/1159) recovered ten calls at 3.2 MS/s.

## What ran

2026-12-28, Linux x86-64, AMD Ryzen 9 PRO 8945HS, Rust 1.101.0, release builds. The replay compares [bcee628a](https://github.com/jasonherald/rtl-sdr/commit/bcee628ac4aea998cbbc058094963fe77039dc78) with [d5b24773](https://github.com/jasonherald/rtl-sdr/commit/d5b24773cdeea066e2f7cee607d68adb5741f714). The live results below are from the earlier verification of [3e6ea2df](https://github.com/jasonherald/rtl-sdr/commit/3e6ea2dff7b7af2f7b56ef6435b9d34c54a04505) with the [original harness](https://github.com/jasonherald/rtl-sdr/commit/f7d4d1150283bfdcd12f6af9c0bcfd9600ee0feb). The drivers were `libairspy-rs` 0.4.7 and `librtlsdr-rs` 0.3.0.

The [controller comparison](../../crates/sdr-core/src/controller/tests/cluster/comparison.rs) feeds IQ through tuning, filtering, detection, receiver gates, demodulation and final speaker mute. The sink stays offline. Synthetic sources have no USB delay or loss. Only the synthetic tests know which signals arrived and when. Timing stops when the block is ready for the audio sink. It excludes device playback latency and speech recognition.

### Repeat without USB

Run from the repository root. The first command includes the older Cluster comparisons, the Range Search timing and sweep matrices, and the long search test. The second checks the three arrival phases around the partial FFT. The third runs the regular suite with the Linux widget tests on a virtual display.

```sh
cargo test --release --locked -p sdr-core --lib --features sdr-transcription/whisper-cpu \
  controller::tests::cluster:: -- --ignored --skip ::live:: --nocapture --test-threads=1

cargo test --release --locked -p sdr-core --lib --features sdr-transcription/whisper-cpu \
  early_calls_reach -- --nocapture --test-threads=1

GTK_A11Y=none dbus-run-session -- xvfb-run -a cargo test --workspace --locked \
  --features sdr-ui/gtk-tests --no-fail-fast
```

The first two commands report measurements in the combined stdout and stderr. Look for `timing,`, `walk,` and `arrival,` records. The Rust test runner can put a test name before the first record. All medians use the middle value or the average of the two central values. P95 uses the nearest rank.

## Same signals on three scanner modes

The [timing test](../../crates/sdr-core/src/controller/tests/cluster/comparison/range.rs) uses 145.9875 and 146.0125 MHz, manual −40 dB squelch, 12.5 kHz filters, automatic decimation and 100 ms dwell. A 520 ms sample clock runs continuously across tunes. The second channel transmits a 1 kHz tone with 1.5 kHz deviation and a 100 Hz sub-tone. The original bookmark profile uses a 50 ms hang. Range Search uses its default 2 s reply delay. Only one transmission is scheduled per channel.

For each of 13 rates, start a 70 ms call or a 30 ms burst at 80, 83, 87 and 91 ms. A stereo frame counts when either sample exceeds 0.001 in absolute value at 48 kHz. First audio is measured at the end of the first read containing such a frame. A large read can finish after the transmitter stops. The audio duration can include filter decay.

| Mode | 70 ms with any audio | With ≥40 ms audio | First audio min / median / P95 / max (ms) | Sustained call median (ms) | 30 ms with audio |
| --- | ---: | ---: | ---: | ---: | ---: |
| Range Search | 52/52 | 52/52 | 53.00 / 57.93 / 109.61 / 116.61 | 58.24 | 0/52 |
| Cluster | 52/52 | 52/52 | 53.00 / 57.93 / 109.61 / 116.61 | 58.24 | 0/52 |
| Sequential | 10/52 | 0/52 | 72.84 / 80.73 / 85.00 / 85.00 | 96.00 | 0/52 |

- At the [original 80 ms onset](https://github.com/jasonherald/rtl-sdr/pull/1132), Range Search and Cluster delivered 58.17–58.83 ms of above-floor audio on the correct channel. Sequential started on the other channel and missed all 13. The ten later Sequential hits were tails of at most 6.44 ms. First-audio statistics include audible runs only.
- All modes reached the sustained caller and picked the stronger, first channel in the overlap case at every rate. No wrong owners were observed. Range Search checked every audible read and matched discovery starts, transcript frequencies and terminal events.
- Range Search produced zero false discoveries or audible hits in 117 negative cases per display setting. These include the short bursts, background noise, a below-squelch carrier, a strong outside neighbor, DC and a carrier halfway between centers. The harness checks both PCM channels for exact silence independently of discovery and transcript ownership. Cluster also stayed silent. Sequential stayed silent on the 104 comparable cases. A DC offset follows its tune directly onto each selected channel, so that control only applies to the two modes parked between channels.
- Turning the waterfall FFT on produced identical first-audio positions, owners and short-call frame counts for all 195 Range Search pairs. The test verifies FFT publication separately. It excludes GTK drawing and GPU load.

The 767 `timing` records give profile, rate in Hz, mode, scene, onset in ms, FFT enabled, tune requests, CPU percent, real-time multiple, first audio in ms, owner in Hz and above-floor frames for Short. `none` means no audible block. CPU is Linux scheduler time charged to the DSP test thread divided by IQ duration, as a percentage of one core. Speed is IQ duration divided by elapsed time. These measurements include controller startup and reads, excluding waveform preparation and Stop.

| Profile | Median CPU | P95 CPU | Slowest real-time multiple |
| --- | ---: | ---: | ---: |
| Range Search, FFT off | 2.30% | 4.41% | 16.46× |
| Range Search, FFT on | 2.30% | 4.41% | 16.14× |
| Cluster, FFT off | 1.92% | 4.21% | 16.91× |
| Sequential, FFT off | 4.00% | 6.70% | 13.46× |

## Window boundaries, misses and controls

The [sweep test](../../crates/sdr-core/src/controller/tests/cluster/comparison/range/sweep.rs) runs 520 combinations of source rate, grid, direction and signal schedule. It checks the planned list against the eligible grid in order, then matches actual tune requests, window serials, centers and both endpoints through wrap and return to 146 MHz. A single window stays on the same tune for at least 520 ms. No extra in-window retunes occurred.

- Grids start at 150 MHz. They cover a singleton, 64 channels spaced 12.5 or 25 kHz apart, a converted 64-channel grid and all 801 centers through 160 MHz. The converted fixture adds 120 MHz at the tuner, uses 2× decimation and an 8 kHz filter, and locks out both endpoints and two interior channels. Other fixtures use 1× and 12.5 kHz filters.
- Transmit on the first eligible center in each visit, then Skip after the first audible block. Reversing direction exercises the opposite side of every seam. Both the 65 ms and 80 ms onsets produced the correct discovery and audio owner in every visit. A 30 ms burst starting at 65 ms produced zero hits in 460 attempts.
- **Away from the signal**, the 801-center control schedules one 70 ms burst at the far endpoint as the first window starts. All 26 bursts ended before the receiver arrived. They are excluded from the in-window counts. Other quiet runs contain no transmission. Neither group produced a hit.

The `walk` fields are profile, rate in Hz, grid, direction, probe, windows, elapsed IQ milliseconds, CPU percent, real-time multiple and audible visits. The 801-center quiet upward replay took 825.754 ms and 275.251 ms at the two Airspy rates and 11,403.264 ms and 552.960 ms at the lowest and highest RTL rates. Retunes consume no simulated samples. The slowest sweep replay ran at 3.47× real time including IQ generation. These numbers measure processing capacity. Actual revisit times follow below.

### Short calls near an FFT boundary

At 3.2 MS/s the 65 ms onset landed in the tapered tail of an FFT. The weak partial spectrum failed the check that distinguishes neighboring channels. The detector discarded the preceding quiet history, and normal verification outlasted the 70 ms transmission. This cost one call per direction on the 64-channel dense grid and four per direction on the 801-channel grid.

The [detector](../../crates/sdr-scanner/src/cluster/detector/band.rs) now allows one such frame after three quiet observations. Both of the next two observations must locate the signal in the channel, meet the opening threshold and exceed the partial frame’s in-band power by more than 40 dB. Repeated ambiguous power, an interrupted attack or a stream reset invalidates the evidence. Squelch and sustained RF checks still apply. The replay requires every scheduled in-window call to pass.

| Onset after tune | Before | After | First audio min / median / P95 / max (ms) |
| --- | ---: | ---: | ---: |
| 65 ms | 450/460 | 460/460 | 52.33 / 63.00 / 66.07 / 66.07 |
| 80 ms | 460/460 | 460/460 | 56.00 / 64.00 / 116.61 / 116.61 |

Each `arrival` record gives the receiver, rate, grid, direction, onset in ms, zero-based visit and time from onset to the first audible read in ms. The focused 3.2 MS/s replay caught all ten calls at each of 64, 65 and 66 ms, with first audio after 53.76, 63.00 and 62.00 ms respectively. A separate [receiver test](../../crates/sdr-scanner/tests/cluster_receiver/onset.rs) changes the modulation mid-call to check playback order.

All 767 three-mode timing records retained the same tune counts, owners, first-audio positions and short-call frame counts. Across the 520 sweep cases, median DSP CPU was 2.09% of one core in both isolated runs. P95 went from 8.13% to 8.08%. These percentages include synthetic IQ generation and vary with host load.

## CTCSS identification

[Range Search tone identification](https://github.com/jasonherald/rtl-sdr/issues/1145) listens to one confirmed NFM channel. The receiver supplies continuous 48 kHz mono audio after deemphasis and before the speaker high-pass filter. Buffered opening audio goes straight to the listening and transcript paths. Analysis begins on subsequent verified blocks. Waiting for a tone cannot keep a search on a channel.

The [identifier](../../crates/sdr-dsp/src/tone_detect/identify.rs) shares the 51 supported tones, Goertzel coefficients and 400 ms window size with the normal CTCSS gate. One streaming bank serves the search, independent of the number of channels. In each window the winner must reach the default normalized magnitude of 0.1, exceed or equal 1.5 times the magnitude of **every** competing tone and reach 0.001 peak amplitude. Three consecutive windows must agree. A phase error over 45° between windows restarts confirmation. This rejected a 120 Hz hum that the magnitude test alone labeled 118.8 Hz. A steady signal matching an actual supported tone can still fool the detector.

Quiet intervals discard partial evidence, including during the reply delay. A reply must establish its own tone. Progress and final measurements carry the call identity, the latest transmission’s reading and any conflict within that call. Discoveries suppresses the bookmark suggestion when the latest transmission is unknown or the frequency has multiple confirmed tones. Choosing a tone in the dialog uses the ordinary CTCSS gate on recall.

Run the [on/off comparison](../../crates/sdr-core/src/controller/tests/cluster/range/tones.rs) with the following command.

```sh
cargo test --release --locked -p sdr-core --lib --features sdr-transcription/whisper-cpu \
  range_ctcss_cost -- --ignored --nocapture --test-threads=1
```

Each `ctcss` record gives identification enabled, DSP thread CPU as a percentage of one core, milliseconds from RF onset to the first audible read and stereo frame count. The test alternates the order over ten pairs. Each run feeds the controller a 1.8 s call with 100 Hz CTCSS at 200 kS/s, in 10 ms reads with the high-pass filter enabled. It excludes signal generation, USB transport and playback.

On this machine, median CPU was 2.10% of one core with identification off and 2.16% with it on. All 20 runs produced one hit, the first audible read at 60 ms and 86,400 stereo frames. The separate equality test compared each read and every transcript message, including sample order. The [GTK tests](../../crates/sdr-ui/src/window/dsp_events/scanner_handoff_tests/range_panel/bookmarks/tones.rs) saved and recalled 151.4 Hz, then verified that the recalled gate rejected 150.0 Hz and opened for 151.4 Hz.

## Live hardware

One Airspy and one RTL2838 were attached at the same time. Each ran alone, with bias power off, temporary settings, the waterfall FFT off and no recording. The [hardware test](../../crates/sdr-core/src/controller/tests/cluster/comparison/live/search.rs) starts at 146 MHz, warms up on 300 ms of IQ, then measures three complete upward sweeps of the 801 centers from 150 to 160 MHz. The 100 ms dwell is the idle setting. Verifying candidates takes additional time even when the −1 dB manual gate rejects them. No call took ownership during these sweeps.

| Receiver | MS/s | Usable MHz | Windows | Median sweep s | Sweep range s | Gap median ms | Gap P95 ms | CPU % | Input % | Restore ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Airspy | 2.5 | 2 | 6 | 4.842 | 4.837–4.865 | 116.7 | 120.1 | 5.69 | 90.83 | 5.2 |
| Airspy | 10 | 8 | 2 | 4.654 | 3.904–4.825 | 62.9 | 69.1 | 17.70 | 98.46 | 4.4 |
| RTL-SDR | 0.25 | 0.2 | 58 | 62.639 | 62.638–62.639 | 1079.8 | 1080.5 | 0.22 | 18.15 | 555.9 |
| RTL-SDR | 1.024 | 0.8192 | 13 | 6.041 | 5.401–6.682 | 294.1 | 294.8 | 1.09 | 41.49 | 159.4 |
| RTL-SDR | 1.536 | 1.2288 | 9 | 3.953 | 3.952–4.039 | 201.9 | 202.3 | 2.97 | 65.37 | 116.4 |
| RTL-SDR | 1.792 | 1.4336 | 8 | 3.324 | 2.668–4.055 | 177.4 | 178.2 | 2.84 | 72.04 | 33.6 |
| RTL-SDR | 1.92 | 1.536 | 7 | 2.340 | 2.338–3.024 | 167.6 | 169.2 | 2.81 | 70.91 | 100.3 |
| RTL-SDR | 2.048 | 1.6384 | 7 | 2.655 | 2.654–2.720 | 162.3 | 164.3 | 2.52 | 61.18 | 31.9 |
| RTL-SDR | 2.16 | 1.728 | 6 | 2.314 | 2.312–2.314 | 152.9 | 153.9 | 2.93 | 65.08 | 92.4 |
| RTL-SDR | 2.4 | 1.92 | 6 | 3.520 | 2.157–4.288 | 140.4 | 142.0 | 4.38 | 79.83 | 87.5 |
| RTL-SDR | 2.56 | 2.048 | 5 | 1.847 | 1.181–1.853 | 133.5 | 135.9 | 3.27 | 69.16 | 82.5 |
| RTL-SDR | 2.88 | 2.304 | 5 | 1.751 | 1.750–1.751 | 122.0 | 122.3 | 4.05 | 75.64 | 76.9 |
| RTL-SDR | 3.2 | 2.56 | 4 | 0.949 | 0.947–0.949 | 113.8 | 115.4 | 2.14 | 56.92 | 31.8 |

- **Rate and span.** Each source reported the requested rate. The physical sample clock was not independently calibrated. The 1× plan reserves 10% at each capture edge. Whole filters, DC clearance and reference bands can further reduce the usable channel count. Two windows can still take several seconds if many candidates need verification. Ambient signals and host load varied across runs.
- **Gap.** Wall time from entering the read that triggers a retune to receiving the first settled status on the next visit. It includes processing, driver work, fresh IQ and settling. The opening tune and the last unobserved settling interval are excluded. Sweep time runs from the first confirmed window to its next confirmation. Restore covers the synchronous Stop command back to the manual tune, once per rate.
- **CPU and input.** DSP thread CPU as a percentage of one core during the observation, including waits in elapsed wall time. Input is the number of pairs delivered divided by the nominal continuous input over that time. Deliberate pauses and discarded partial buffers at retunes reduce this fraction. It cannot quantify lost IQ. At 250 kS/s one RTL transfer of 131,072 pairs takes about 524 ms. Retuning waits for the old reader and a new buffer. The initial fixed 90 s test timeout expired after one sweep at that rate. The reported rerun uses a window-count-dependent timeout.
- **Loss and restoration.** Both Airspy rates reported zero driver and bridge losses after warm-up, after search and after stopping the source. RTL-SDR confirmed fresh stream segments and completed without a reported discontinuity. Its source exposes no numeric driver or bridge loss counters, including after Stop. All 13 rates restored 146 MHz and released the device. Known RF onset, weak-signal sensitivity and audio quality over the air remain unmeasured for both receivers.

### Repeat with hardware

Close SDR applications first. Use Linux with `lsusb`, `pgrep` and `fuser` available and permission to use the receiver. Select one device per run. The test checks for an idle USB node before opening each rate. The first open discovers the actual rate and firmware list, so an Airspy can start at a different rate from the initial request. Subsequent opens must match the selected rate exactly. It accepts a single Airspy or a single recognized RTL tuner on USB ID `0bda:2838` or `0bda:2832`. Without an explicit selection it skips device access. Both runs leave bias-T off. Allow several minutes for the RTL-SDR.

```sh
SDR_RANGE_RECEIVER=airspy cargo test --release --locked -p sdr-core --lib \
  --features sdr-transcription/whisper-cpu hardware_sweeps -- --ignored --nocapture --test-threads=1
SDR_RANGE_RECEIVER=rtl cargo test --release --locked -p sdr-core --lib \
  --features sdr-transcription/whisper-cpu hardware_sweeps -- --ignored --nocapture --test-threads=1
```

Each `hardware` line gives the source, rate, window count and starting loss counters. Group `sweep_ms` and `gap_ms` by rate, excluding gap index zero from retune statistics. `observed` gives seconds, CPU %, input %, restore ms and loss counters. `after_stop` gives the final counters. `None` means unavailable.

## Session and operator checks

- On each simulated source path the stress test completed 1,024 consecutive window visits with stable audio buffer capacity, no stale owner and no discovery progress on silence. It then ran 32 rapid restarts and sent an obsolete Stop to each new session. Only the current Stop terminated it.
- The [controller tests](../../crates/sdr-core/src/controller/tests/cluster/range) cover Hold through silence, reopen, Skip during overlap, ordered speaker and transcript samples, recognition backlog, voice rejection, source loss and failed restoration. Recording and satellite conflicts are checked before takeover. A successful search interrupts manual recording only after a confirmed tune.
- The [GTK tests](../../crates/sdr-ui/src/window/dsp_events/scanner_handoff_tests/range_panel) start with no bookmarks, process confirmed calls, Hold, Skip, lock out a second channel, change windows and stop. Saving the earlier discovery writes 150,012,500 Hz with scanner membership off. The next start carries only the accepted exclusion. Other tests check unlocking, cancellation during tuning, bounded history (256 frequencies), resumed satellite handoffs and delayed events from old visits. Local widget verification used an isolated GTK Broadway display and D-Bus session. CI uses Xvfb.
