# Replaying the May 2026 ISS SSTV recordings

None of the 18 May WAVs produced a readable header, a decoded row or
a picture. This includes the May 9 candidate at 285 seconds. Two
October recordings known to contain SSTV produced three recognizable
320 × 240 images. The May result does not establish whether the ISS
was transmitting at the receiver's location.

## Method

The recorder names each file `audio-ISS-ZARYA-<stamp>.wav` in local
time. The stamps in this archive use Eastern daylight time (UTC−4).
For every recording the start plus audio duration agrees with the
file modification time within two seconds. The [Series 32 window](https://github.com/jasonherald/rtl-sdr/issues/638)
ran from May 8 at 10:30 UTC to May 12 at 16:40 UTC. Eleven recordings
fall inside. The early May 8 and late May 12 recordings were outside.

Run the following commands from the repository root with a fresh
output directory and the original WAVs. All files here are 48 kHz
stereo float audio. No radio or display is required. The replay saves
images in a subdirectory named after each WAV without its extension.
It rejects repeated names and existing subdirectories before decoding.

```bash
cargo build --locked --release -p sdr-radio --example sstv_decode_wav
replay=target/release/examples/sstv_decode_wav
audio="$HOME/sdr-recordings"
out=$(mktemp -d)
"$replay" "$out/cold" "$audio"/audio-ISS-ZARYA-2026-05-*.wav
"$replay" --robot36 "$out/seeded" "$audio"/audio-ISS-ZARYA-2026-05-*.wav
"$replay" "$out/control" "$audio"/audio-ISS-ZARYA-2026-10-02-*.wav
```

The example averages left and right, streams blocks of 2,048 samples
through the same slowrx 0.9.0 analytic decoder as live reception and
applies the same line expansion and noise rejection. The input starts
after FM demodulation. It cannot recover signal lost in the RF chain
or the recorded audio.

Each file starts independently. A cold start needs an identified VIS
header before the decoder can recover later missing headers. The second
May sweep seeds the fallback with [Robot 36](https://github.com/jasonherald/rtl-sdr/issues/648),
as if a prior pass had established the mode. That enables lost-header
and sync-based starts while still accepting other valid headers.

## Per-recording results

Both May sweeps gave identical counts. The October controls used a cold
start. Lines include every decoded row event. Partial lines are the
subset in unfinished frames. Complete counts only accepted images.
All recordings had zero unknown headers, fallback starts, sync-only
starts and noise-rejected completions.

| Local stamp | UTC start | Group | Sec | VIS | Lines | Partial | Complete |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 2026-05-04-223827 | 05-05 02:38:27 | Outside | 392.56 | 0 | 0 | 0 | 0 |
| 2026-05-05-050845 | 05-05 09:08:45 | Outside | 298.46 | 0 | 0 | 0 | 0 |
| 2026-05-05-064809 | 05-05 10:48:09 | Outside | 237.35 | 0 | 0 | 0 | 0 |
| 2026-05-06-055544 | 05-06 09:55:44 | Outside | 464.43 | 0 | 0 | 0 | 0 |
| 2026-05-07-050811 | 05-07 09:08:11 | Outside | 547.44 | 0 | 0 | 0 | 0 |
| 2026-05-08-042041 | 05-08 08:20:41 | Outside | 535.46 | 0 | 0 | 0 | 0 |
| 2026-05-08-210220 | 05-09 01:02:20 | Event | 439.04 | 0 | 0 | 0 | 0 |
| 2026-05-08-224508 | 05-09 02:45:08 | Event | 178.35 | 0 | 0 | 0 | 0 |
| 2026-05-09-033618 | 05-09 07:36:18 | Event | 238.40 | 0 | 0 | 0 | 0 |
| 2026-05-09-051541 | 05-09 09:15:41 | Event | 178.43 | 0 | 0 | 0 | 0 |
| 2026-05-09-201514 | 05-10 00:15:14 | Event | 400.64 | 0 | 0 | 0 | 0 |
| 2026-05-09-215135 | 05-10 01:51:35 | Event | 521.66 | 0 | 0 | 0 | 0 |
| 2026-05-10-042212 | 05-10 08:22:12 | Event | 479.49 | 0 | 0 | 0 | 0 |
| 2026-05-10-210345 | 05-11 01:03:45 | Event | 549.25 | 0 | 0 | 0 | 0 |
| 2026-05-11-201607 | 05-12 00:16:07 | Event | 481.66 | 0 | 0 | 0 | 0 |
| 2026-05-12-024704 | 05-12 06:47:04 | Event | 556.46 | 0 | 0 | 0 | 0 |
| 2026-05-12-042414 | 05-12 08:24:14 | Event | 488.49 | 0 | 0 | 0 | 0 |
| 2026-05-12-192842 | 05-12 23:28:42 | Outside | 332.42 | 0 | 0 | 0 | 0 |
| 2026-10-02-115850 | 10-02 15:58:50 | Positive | 511.78 | 1 | 240 | 0 | 1 |
| 2026-10-02-182949 | 10-02 22:29:49 | Positive | 517.34 | 2 | 480 | 0 | 2 |

The three October images showed the same slides as the archived
[earlier](../../images/sstv/sstv-ISS-ZARYA-2026-10-02-115850/img0.png)
and [later](../../images/sstv/sstv-ISS-ZARYA-2026-10-02-182949/img0.png)
passes, including the [second image](../../images/sstv/sstv-ISS-ZARYA-2026-10-02-182949/img1.png).
These are visual checks. Pixel values differ from the original exports.

## What happened at 285 seconds on May 9?

In `2026-05-09-201514`, some spectral peaks fell near the 1,200 Hz
sync frequency. A separate analysis of seconds 280–290 used a 12 kHz
mono resample, 20 ms Hann windows every 5 ms and a 600-point FFT.
Of 2,000 windows, 171 peaked within 25 Hz of 1,200 Hz in the
500–3,300 Hz band. None peaked within 150 Hz of the expected 1,900 Hz
leader. The strongest peak in each window stayed below 1,500 Hz.

The sync pulses also lacked the expected repetition. Folding the
1,140–1,260 Hz fraction of band power into 150 ms Robot 36 lines
gave a peak only 0.71 dB above the mean. Nearby 149 and 151 ms
periods gave 0.69 and 0.80 dB using the same 9 ms windows at 1 ms
spacing. A narrowband peak alone is insufficient evidence of SSTV.

### Weak-header check

For each interval below, split the original stereo midpoint into ten
1.2-second clips. Add a continuous-phase 910 ms Robot 36 header
(VIS 0x08 with even parity, no mistuning) beginning at 100 through
109 ms respectively. Use a fresh analytic decoder per clip with
1,024-sample blocks and no fallback. The level is the injected tone's
RMS relative to the original full-band audio RMS over the header,
so the values measure audio-level sensitivity. RF signal-to-noise ratios
cannot be inferred from this test.

| Interval | No injection | −12 dB | −6 dB | −3 dB | 0 dB | +3 dB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 279–291 s | 0/10 | 0/10 | 0/10 | 4/10 | 9/10 | 10/10 |
| 110–122 s | 0/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 |

The suspect segment masks weak headers much more than the comparison
segment. It lacks a convincing leader or line rhythm, so this result
doesn't justify relaxing live VIS detection. The [original report](https://github.com/jasonherald/rtl-sdr/issues/878)
notes a 137 MHz filter in the 437.550 MHz signal path. That is a
plausible contributor, but the WAVs alone cannot isolate the cause.

## Archive recommendation

The 18 May files total 2.81 GB. Keep the May 9 candidate, one quiet
comparison and the October positive controls for regression testing.
Leave the other recordings archived pending a separate retention decision.
The replay only reads its inputs.
