# SDR-RS

[![Codacy grade](https://app.codacy.com/project/badge/Grade/fe36c440330540af973f0d4bc408026a)](https://app.codacy.com/gh/jasonherald/rtl-sdr/dashboard?utm_source=gh&utm_medium=referral&utm_content=&utm_campaign=Badge_grade)
[![Codacy coverage](https://app.codacy.com/project/badge/Coverage/fe36c440330540af973f0d4bc408026a)](https://app.codacy.com/gh/jasonherald/rtl-sdr/dashboard?utm_source=gh&utm_medium=referral&utm_content=&utm_campaign=Badge_coverage)

SDR-RS is a **Linux software-defined radio receiver** written in Rust with GTK4 and libadwaita. Tune an RTL-SDR or Airspy, connect to a remote receiver, or replay an IQ recording. Scan bookmarked channels with live captions, or let the radio automatically capture satellite images and weather charts.

[Build and install](#build-and-install) · [Try it without a radio](#try-it-without-a-radio) · [First station](#tune-your-first-station) · [Capture gallery](images/README.md) · [Keyboard shortcuts](#keyboard-shortcuts) · [Architecture](#architecture)

![SDR-RS playing a synthetic FM recording at 100 MHz with the Radio panel, spectrum, waterfall and signal history visible](screenshots/sdr-rs.png)

## Build and install

Install Rust with [rustup](https://rustup.rs/). The [toolchain file](rust-toolchain.toml) selects **Rust 1.101.0** with Clippy and rustfmt. The workspace uses the 2024 edition.

The desktop app needs GTK 4.10+, libadwaita 1.5+, PipeWire, libusb and D-Bus. The commands below include the build tools for the default **Whisper CPU** backend. A GPU is optional.

**Arch Linux**

```bash
sudo pacman -S base-devel git gtk4 libadwaita pipewire libusb dbus clang cmake
```

**Ubuntu or Debian** with the GTK and libadwaita versions above

```bash
sudo apt install build-essential git pkg-config cmake libclang-dev \
  libgtk-4-dev libadwaita-1-dev libpipewire-0.3-dev libusb-1.0-0-dev libdbus-1-dev dbus-daemon
```

From the repository root, build and run directly with Cargo.

```bash
cargo run --release --locked -p sdr
```

To install a desktop launcher, run the installer as your regular user.

```bash
make install
sdr-rs
```

Cargo builds `target/release/sdr`. The installer puts it at `~/.cargo/bin/sdr-rs` and adds the desktop entries and icon. When updating a running copy, the installer stops it after compilation and relaunches it after the install. Finish any active recording first.

See [transcription builds](#transcription-builds) for Sherpa-ONNX and GPU options.

## Try it without a radio

The repository includes real recordings you can decode with Rust alone. Run either example from the repository root and open the resulting PNG in `target/`.

```bash
# NOAA 19 satellite image from an archived APT pass
cargo run --locked -p sdr-dsp --example apt_decode_wav -- \
  crates/sdr-dsp/tests/data/noaa19_apt_11025hz.wav target/noaa19.png

# Marine weather chart from an HF radiofax broadcast
cargo run --locked -p sdr-dsp --example wefax_decode_wav -- \
  crates/sdr-dsp/tests/data/wefax_surface_48hr_11025hz.wav target/wefax.png --sync
```

Expect a 2080 × 1635 satellite image and an 1809 × 893 weather chart. The weatherfax recording ends early, so the decoder warns about a truncated WAV and writes the chart from the available audio. See the [recording notes](crates/sdr-dsp/tests/data/README.md) for details.

These examples take demodulated **audio**. To replay a capture in the desktop app, choose **General → Source → Device → File** and enter the path to a two-channel **IQ** WAV. The first channel carries I and the second carries Q. Both 16-bit PCM and 32-bit float work.

## Tune your first station

1. Open **General** with `Ctrl+1`. Under **Source**, select your RTL-SDR or **Airspy R2 / Mini**. Use **Airspy Unit** to choose between connected Airspy receivers.
2. Select **WFM** in the header. Scroll over the frequency digits to tune a local FM broadcast station.
3. Press **Play**. A signal appears as a peak in the spectrum and a bright vertical band in the waterfall. Drag the highlighted channel to fine-tune it, or drag its edges to adjust the bandwidth.
4. Open **Audio** with `Ctrl+3` to select a PipeWire output device and set the volume.

For a remote radio, select **RTL-TCP (network)** and pick a discovered server or enter its host and port. Choose **Network** for a raw TCP or UDP IQ stream.

The [getting started guide](docs/guides/getting-started.md) walks through reception, and [SDR concepts](docs/guides/sdr-concepts.md) explains IQ, sample rate, decimation and bandwidth. If something goes wrong, the app has kept a log: see [trace a fault](docs/guides/troubleshooting-logs.md).

## Features

### Radio and display

- Choose from ten modes — WFM, NFM, AM, USB, LSB, DSB, CW, RAW, LRPT and WEFAX.
- Configure gain, AGC, frequency correction, bias tee, direct sampling and upconverter offset where supported by the receiver.
- Use WFM stereo, FM de-emphasis, noise blanking, FM noise reduction and an audio notch filter. Gate audio by signal level, automatic noise-floor tracking, CTCSS tone or voice activity.
- Zoom the spectrum, reset the tuned channel and monitor signal history. The status bar shows antenna lengths for the tuned frequency.
- Adjust FFT size, window, refresh rate, averaging, color map and dB range. Turn off **Show waterfall** to suspend FFT processing while listening or recording.
- Export the waterfall as a PNG. In **Preferences → General**, you can also enable close-to-tray and start at login.

### Bookmarks and scanning

Save a tuning profile with each bookmark, including mode, bandwidth and squelch settings. Open **Bookmarks** with `Ctrl+B` to search and recall channels. Mark channels for scanning, set priority and adjust dwell and hang times in **Scanner**. Press `F8` to start or stop the rotation. You can skip a channel for the rest of the session.

**Sequential** is the default. To try **Cluster** on Linux, start a local Airspy or RTL-SDR with **Play**, enable manual or automatic squelch, then choose **Scanner → Scan mode → Cluster** before pressing `F8`. Leave FM IF noise reduction off. With squelch disabled the receiver cycles through windows silently.

With **automatic squelch**, Sequential measures the noise floor after each retune. Audio and transcription stay muted during calibration, which can take about a second. The configured dwell starts once the receiver has settled and the squelch can detect calls. You can skip or stop at any time.

On a bookmark with **CTCSS** enabled, both modes wait for three matching 400 ms windows before opening audio and transcription. On a busy channel, Sequential allows up to 1.73 seconds for tone verification, including calibration. If a reply starts during the hang time, both modes let the tone check finish. Short calls can end before confirmation.

With **voice squelch** enabled, both modes wait for the SNR or Syllabic detector to open before playing or transcribing a call. On a busy channel, Sequential allows up to 350 ms for that check. If you also require a CTCSS tone, both checks must pass within its 1.73-second limit. Quiet channels keep their configured dwell.

Cluster listens for replies throughout the configured hang time. If the carrier drops and returns just before hang expires, Cluster can stay on the bookmark to finish checking the reply. For voice alone, that extra wait ends 350 ms after the returning carrier was detected. With CTCSS enabled, both checks share the tone deadline. A transmitter that stays keyed after speech ends gets only the configured hang time once the voice gate closes.

Cluster groups nearby NFM bookmarks into receiver windows. A window covers the part of the sample rate that the receiver passes evenly, whatever mode you used before. For an Airspy at 2.5 MS/s that is 1.4 MHz. Other receivers and rates have not been measured and leave out a tenth at each edge. A higher rate can mean fewer windows. The panel shows the tuned window and highlights the confirmed channel. The speaker and transcript follow one call at a time. **Priority interruption** is off by default. Turn it on to let a confirmed higher-priority channel in the same window interrupt a call. Calls in other windows can be missed.

For short calls, use manual squelch. When a new NFM signal starts after a quiet period, Cluster can save about 30 ms of opening audio and play it once the call is confirmed. Automatic squelch, CTCSS, voice filtering and priority interruptions keep their usual checks.

Starting a scan ends a manual audio or IQ recording. Editing the list or skipping a channel rebuilds the windows. Stopping Cluster restores the manual tune. If the list includes another mode or cannot fit the supported windows, the panel explains why the whole list is running in Sequential. A failed tune or interrupted stream stops Cluster. File and network sources require Sequential. See the [scanner comparison](docs/research/cluster-scan-comparison.md) for timing, CPU use and the effect of retuning.

**Scanning and transcription can run together.** Channel markers identify the source of each conversation in the transcript. Manual tuning, recalling a bookmark or changing modes stops the scanner.

To import frequencies from [RadioReference](https://www.radioreference.com), sign in with a premium account under **Preferences → Accounts** and choose **Test & Save**. Open the frequency browser in the header, search by US ZIP code and select channels to import. The desktop keyring stores your credentials.

### Range Search on Linux

Use **Range Search** to discover NFM traffic without creating bookmarks. One tuner checks a group of channels together, then moves to the next receiver window. The speaker and transcript follow one confirmed call at a time. A signal outside the current window can come and go unheard.

1. Start a local Airspy or RTL-SDR with **Play**. Use tuner mode on RTL-SDR. Enable manual or automatic squelch and turn off FM IF noise reduction. For short calls, try manual squelch just above the noise. Stop any competing decoder or scheduled capture first. A successful start ends a manual audio or IQ recording.
2. Choose **Scanner → Scan mode → Range Search** or mark a span on the display as described below. Try **150.000** to **150.050** MHz, **12.5** kHz spacing and a **12.5** kHz filter. The five centers are 150.000000, 150.012500, 150.025000, 150.037500 and 150.050000 MHz. **Down** reverses the same steps. If the upper limit falls between steps, **Preview** shows the last reachable center. Keep the filter no wider than the spacing.
3. Check the window count and press `F8`. The manual dial stays parked. **Receiver window** shows current coverage and **Channel** shows the station you hear. Search wraps automatically and works with the waterfall hidden. **Window dwell** sets idle listening time and **Reply delay** keeps the channel open for a response.
4. Choose **Hold** to stay through silence, **Resume** to continue automatically or **Skip** to move on temporarily. **Lock out** excludes the frequency across restarts for these limits and spacing. Stop with `F8` to edit the range. Under **Locked frequencies**, select **Unlock** for one frequency or **Clear all…** for the grid.
5. Choose **Bookmark** on a confirmed call or the bookmark icon in **Discoveries**, even after stopping. The dialog keeps the selected RF center and NFM filter as the receiver moves. Check the name and choose **Save**. For an existing frequency, enter a different name and choose **Save separately**. Saving leaves reception and exclusions alone. Enable **Include in scanner** in Bookmarks to add the station to a bookmark scan.
6. Press `F8` during search to return to the parked tune and settings. Tuning manually or recalling a bookmark ends the search and uses the new selection. Check the status if the receiver disconnects or cannot restore the tune.

**Select range** starts with the full visible span during local reception. Drag across the spectrum or waterfall in either direction. The dashed gold band shows your selection and the readout shows the limits and width. With keyboard focus on **Select range**, press Space, then use ←/→ for the lower limit and Shift+←/→ for the upper limit. Each press moves one percent of the visible span. Escape cancels. Zooming, retuning or switching receivers cancels the mark too.

Choose **Search this range** to review the draft in Scanner. Edit either limit to the nearest Hz and check the first and last centers, spacing, count and exclusions. **Cancel selected range** restores the previous form. Only Start (`F8`) saves the selected range and requests a search. Preview leaves recordings and bookmarks alone.

**Discoveries** keeps the 256 most recently heard frequencies in memory. Sort by last heard, frequency or call count. Select a row to see local timestamps, mode and filter width without retuning. Peak IF is in dBFS before volume adjustment. Replies within the delay count as one call. Active time excludes silence and time on other windows. Results survive Stop, a refused start and automatic resumption after a satellite pass. A newly confirmed search, **Clear history** or closing the app clears the list. Clearing history leaves the live call, lockouts and bookmarks alone.

**CTCSS tones** appear on the active channel and in Discoveries after at least 1.2 seconds of consistent tone evidence. Listening and transcription start as soon as the receiver confirms a call. Short calls, competing tones and weak evidence can leave the tone unknown. If a frequency carries different confirmed tones, the row shows **Multiple CTCSS tones**.

To filter a bookmark by a measured tone, turn on **Require … Hz CTCSS** in its Save dialog. The switch starts off and appears only for an unambiguous result. Leaving it off clears any previous CTCSS requirement when you recall this NFM bookmark. The current search keeps listening for all users of the channel.

For frequent revisits, start narrow. Expanding the example to 160.000 MHz gives 801 centers. In the [Linux receiver tests](docs/research/range-search-acceptance.md), the RTL-SDR needed 58 windows at 250 kS/s and four at 3.2 MS/s with 1× decimation. Increasing decimation reduces usable span. Even inside a window, very short calls can end during confirmation.

### Recording and audio output

- **Audio → Record Audio** saves 48 kHz stereo float WAV. Speaker volume has no effect on the recording or transcript.
- **General → Record IQ** saves the raw input before decimation as a two-channel float WAV. Start playback first.
- **Audio → Sink Type** switches between local PipeWire playback and TCP or UDP audio output.

Starting a WAV recording stops scanning and transcription. Starting either of those stops active WAV recording. Recordings and automatically saved images go under `~/sdr-recordings/`.

### Networking

Open **Share** to serve a local RTL-SDR over `rtl_tcp`. One **Control** client tunes the receiver. Multiple **Listen** clients can follow the same IQ stream, with a configurable listener limit. The server owns the dongle while sharing is active.

SDR-RS supports mDNS discovery, pinned favorites, automatic reconnect, optional LZ4 compression and an optional pre-shared key. Compression is negotiated per client. Use a trusted LAN because the key checks access and the stream remains unencrypted.

To run a headless server, start by checking the standalone command's options.

```bash
cargo run --locked -p sdr-server-rtltcp --bin sdr-rtl-tcp -- --help
```

### Satellite images and passes

Open **Satellites** (`Ctrl+7`) and set your ground station by coordinates or US ZIP code. SDR-RS refreshes orbital elements from CelesTrak, predicts passes with SGP4 and can notify you before a pass. Enable **Auto-record satellite passes** and choose a minimum pass quality. For eligible imaging passes the app tunes the radio, opens the viewer, saves received images and restores your previous tuning.

| Signal | What to expect |
| --- | --- |
| [Meteor-M LRPT](docs/guides/lrpt-reception.md) | The catalog includes Meteor-M2 3 and 4 at 137.900 MHz. LRPT produces a live image for each decoded channel and optional color composites. Silence from the speakers is normal. |
| [ISS SSTV](docs/guides/sstv-reception.md) | During ARISS events the app receives slow-scan TV over NFM. The ISS preset uses 437.550 MHz and an 18 kHz channel. The decoder can recover some frames after a missed header. Save each completed image and optionally the pass audio. |
| Amateur satellites | Tune AO-7, SO-50 and PO-101 from the pass list. These are listening targets and do not trigger image recording. |
| NOAA APT | The decoder and viewer remain available for archived captures. NOAA 15, 18 and 19 are absent from the [pass catalog](crates/sdr-sat/src/catalog.rs). |

Enable **Doppler tracking** to follow the frequency shift during a pass. An ISS pass prediction tells you when the station is in range. SSTV transmissions depend on the event schedule.

Check `~/sdr-recordings/pass-log.txt` after an unattended run. Each
auto-record attempt adds a line with the predicted start in UTC, satellite,
peak elevation, protocol, decoded count and the initial PNG save result.
LRPT counts rows across all channels. If you requested audio, the entry
also reports the WAV size observed during logging. If a recording start
is still unconfirmed two seconds after export, the entry says so.
A zero count means the recorder ran without decoding an image. Aborted
handoffs and interrupted recordings are marked separately. Retrying a
save leaves the original entry intact.

If a Meteor pass fails to save, check disk space and permissions. Open the
LRPT viewer (`Ctrl+Shift+L`) and select **Retry PNG**. The app retries the missing
files. If the folder or a saved image has disappeared or changed, the
app saves the whole pass again in a fresh folder. Existing folders get a
numbered sibling. If a file appears at a retry destination, move it aside
first. The app holds up to two failed passes in memory and warns when it
discards the oldest. Quitting discards pending retries.

### HF weatherfax

Follow the [WEFAX reception guide](docs/guides/wefax-reception.md) to set up an HF receiver or SpyVerter, try a scheduled Boston chart and troubleshoot the live image.

With an HF-capable setup, open **WEFAX** (`Ctrl+0`). Select a channel under
**Fax stations** to stay on that frequency. With playback running, **Scan now**
searches the selected station or all stations once and returns to your previous
tune after one chart or the last channel. **Auto-catch WEFAX** keeps listening
for more charts.

The station list covers 17 frequencies at Boston, New Orleans, Point Reyes and
Kodiak. Both scans check scheduled channels first, starting with nearby stations.
They keep the other channels in the rotation for off-schedule broadcasts.

**Next chart** shows the next transmission in UTC and the product name. While scanning, it follows the selected station or the earliest broadcast across all stations in Auto. A manual tune or signal lock narrows it to that frequency. **Scheduled now** reflects the [NWS radiofax timetable](https://www.weather.gov/media/marine/rfax.pdf). Check the receiver status for actual reception. Allow for seasonal substitutions and approximate end times.

Tune the published frequency directly. WEFAX mode applies the audio offset and aligns the image using the phasing signal. When the pulses show steady drift, the decoder adjusts the line timing to keep the chart upright. Short or noisy signals leave the timing at 120 lines per minute.

Select the **Live chart** thumbnail to open the full viewer. **Recent captures**
lists the five most recent PNGs saved in this session. Select one to open it
in a separate SDR-RS window.

Each finished chart saves automatically in `~/sdr-recordings`. **Export PNG**
saves the current chart at any time. Saves in the same second get separate
filenames ending in `-1`, `-2` and so on. The tray warns before quitting while
a chart is being received, queued for saving or written to disk.

Satellite auto-recording takes priority over WEFAX. Once the source accepts the satellite frequency, auto-catch drops the unfinished chart and pauses. The recorder keeps the receiver until the source accepts the original frequency again. During that time, manual retuning, the scanner, ACARS and Orbcomm are unavailable. Scanning resumes after the pass if playback and auto-catch are still on. If the source rejects the return frequency, the app stops playback and reports the error.

Direct sampling, offset tuning and the converter offset stay fixed during auto-catch and satellite recordings. To switch sources during a satellite recording, stop playback first. Stopping playback turns off auto-catch and restores the frequency, mode, bandwidth and VFO offset you had before scanning. If you press Play again immediately, the app queues the restart behind that restore.

If the source rejects the satellite frequency, WEFAX keeps the current chart. On a local RTL-SDR, the app retunes to the previous frequency after a driver error. If that recovery also fails, playback stops to avoid adding unrelated samples to the chart.

For `rtl_tcp`, the app requires a successful command write on a live connection. If the connection drops at the end of a pass, the app queues the original frequency for reconnect and keeps WEFAX paused until the live write succeeds. The protocol does not confirm that the remote tuner changed frequency.

**Received with SDR-RS** · [View the full gallery](images/README.md)

| Meteor-M2 4 · LRPT | ISS · SSTV | NMF Boston · WEFAX |
| :---: | :---: | :---: |
| [![Daytime satellite image from Meteor-M2 4](images/lrpt/lrpt-METEOR-M2-4-2026-10-01-154655/apid64.png)](images/lrpt/lrpt-METEOR-M2-4-2026-10-01-154655/apid64.png) | [![Sputnik slide transmitted from the ISS](images/sstv/sstv-ISS-ZARYA-2026-10-02-182949/img0.png)](images/sstv/sstv-ISS-ZARYA-2026-10-02-182949/img0.png) | [![Marine surface analysis received by HF radiofax](images/wefax/wefax-2026-09-27-041340.png)](images/wefax/wefax-2026-09-27-041340.png) |

### Aircraft and satellite messages

- **Aviation** (`Ctrl+8`) decodes ACARS with a local RTL-SDR or Airspy. Pick the six-channel US or European preset, or enter up to eight custom channels within a 2.4 MHz span. Browse messages by aircraft, log JSON Lines or enable forwarding to a UDP feeder.
- **Orbcomm** (`Ctrl+9`) monitors nine downlinks in the 137 MHz band. View channel activity, packet types, messages, spacecraft positions and upcoming passes. SDR-RS uses orbital data to match decoded positions to spacecraft names.

Stop the scanner before enabling either decoder.

### Transcription

Open **Transcript** (`Ctrl+Shift+1`) to select a model and enable local speech recognition. Choose voice-band or broadband enhancement, or turn it off. The panel shows timestamped text and locks session settings while recognition runs.

| Backend | Models and behavior |
| --- | --- |
| Whisper | Tiny, Base, Small, Medium, Large v3 and Large v3 Turbo. Earshot voice activity detection groups speech into segments. |
| Sherpa-ONNX streaming | Zipformer and Nemotron show live partial captions or just the final text. |
| Sherpa-ONNX offline | Moonshine Tiny/Base, Parakeet TDT/Unified, Canary Flash and Cohere Transcribe use Silero voice detection. On NFM, **Auto Break** can split transmissions when the squelch closes. |

The app is configured for English recognition. Models download on first use. Sherpa builds can switch models between sessions without restarting. The experimental ROCm build supports Cohere Transcribe only.

## Keyboard shortcuts

| Keys | Action |
| --- | --- |
| `Space` / `M` | Play or stop / cycle modes |
| `F8` / `F9` | Toggle the scanner / left panel |
| `Ctrl+1` through `Ctrl+4` | General, Radio, Audio, Display |
| `Ctrl+5` through `Ctrl+7` | Scanner, Share, Satellites |
| `Ctrl+8`, `Ctrl+9`, `Ctrl+0` | Aviation, Orbcomm, WEFAX |
| `Ctrl+Shift+O` | Open the Orbcomm panel |
| `Ctrl+Shift+1` / `Ctrl+Shift+2` | Transcript / Bookmarks |
| `Ctrl+B` | Bookmarks |
| `Ctrl+Shift+A`, `Ctrl+Shift+L`, `Ctrl+Shift+V`, `Ctrl+Shift+F` | APT, LRPT, SSTV and WEFAX viewers |
| `Ctrl+,` / `Ctrl+/` | Preferences / keyboard shortcuts |
| `F1` / `Ctrl+Q` | About / quit |

## Transcription builds

Choose one backend at build time. The default is `whisper-cpu`. Sherpa builds require `--no-default-features`. The backends are mutually exclusive, so `--all-features` fails.

| Build | Install command |
| --- | --- |
| Whisper CPU | `make install` |
| Whisper NVIDIA | `make install CARGO_FLAGS="--release --features whisper-cuda"` |
| Whisper AMD | `make install CARGO_FLAGS="--release --features whisper-hipblas"` |
| Whisper Vulkan | `make install CARGO_FLAGS="--release --features whisper-vulkan"` |
| Sherpa CPU | `make install CARGO_FLAGS="--release --no-default-features --features sherpa-cpu"` |
| Sherpa NVIDIA | `make install CARGO_FLAGS="--release --no-default-features --features sherpa-cuda"` |
| Sherpa AMD | `make install CARGO_FLAGS="--release --no-default-features --features sherpa-rocm"` |

Whisper builds compile whisper.cpp with CMake, a C++ compiler and libclang. Install the corresponding GPU toolkit for accelerated builds.

**Sherpa CUDA** requires Linux x86-64, the NVIDIA driver, CUDA 13 and cuDNN 9. On Arch, install `cuda` and `cudnn`. The installer runs `make check-cuda-system-libs` before building. The first build downloads the Sherpa prebuilt. The installer puts Sherpa and ONNX Runtime libraries in `~/.cargo/bin/sdr-rs-libs/`. See [CUDA runtime details](docs/cuda-runtime.md).

**Sherpa ROCm** requires the HIP runtime, ONNX Runtime with MIGraphX (Arch package `onnxruntime-rocm`) and a local checkout of the [Sherpa fork](https://github.com/jasonherald/sherpa-onnx) at the revision pinned in [Cargo.toml](Cargo.toml). Put it in `~/source/sherpa-onnx` or pass `SHERPA_ONNX_SRC=/path/to/checkout` to Make. The installer builds the C libraries with CMake and caches them in `~/.cache/sdr-rs/sherpa-rocm/`.

## Architecture

The [GTK window](crates/sdr-ui/src/window.rs) sends commands to the [engine](crates/sdr-core/src/engine.rs) and receives events over Rust channels. The DSP thread writes spectrum frames into a shared buffer that the UI reads on its render tick. The engine runs independently of GTK.

Follow one block of samples through [`process_iq_block`](crates/sdr-core/src/controller.rs).

1. The source supplies complex IQ samples. IQ recording and the spectrum FFT use the input sample rate. The desktop receiver uses RustFFT. The DSP crate also includes a wgpu FFT implementation.
2. The IQ front end corrects and decimates the samples. ACARS and Orbcomm read the wideband signal before channel selection.
3. The variable frequency oscillator (VFO) shifts the selected channel to baseband. The receiver resamples and filters the channel. The LRPT decoder takes complex samples here at 144 kHz.
4. The radio applies IF processing, demodulates the channel and filters the audio. Image decoders can read audio before squelch. Audio recording and speech recognition receive the gated signal before volume control. The selected sink receives the final output.

The [Cargo workspace](Cargo.toml) contains 24 packages.

| Area | Packages |
| --- | --- |
| Desktop | `sdr`, `sdr-ui`, `sdr-tray`, `sdr-splash`, `sdr-splash-gtk` |
| Engine and signal processing | `sdr-core`, `sdr-pipeline`, `sdr-dsp`, `sdr-radio`, `sdr-types` |
| Input | `sdr-source-rtlsdr`, `sdr-source-airspy`, `sdr-source-network`, `sdr-source-file` |
| Output and sharing | `sdr-sink-audio`, `sdr-sink-network`, `sdr-server-rtltcp` |
| Settings and channel management | `sdr-config`, `sdr-scanner`, `sdr-radioreference` |
| Pass prediction, decoding and speech | `sdr-sat`, `sdr-lrpt`, `sdr-orbcomm`, `sdr-transcription` |

The USB drivers ([librtlsdr-rs](https://crates.io/crates/librtlsdr-rs) and [libairspy-rs](https://crates.io/crates/libairspy-rs)), [rtl_tcp discovery](https://crates.io/crates/sdr-rtltcp-discovery), [ACARS](https://crates.io/crates/sdr-acars) and [SSTV](https://crates.io/crates/slowrx) are separate crates. The former macOS prototype lives on the [mac-archive branch](https://github.com/jasonherald/rtl-sdr/tree/mac-archive).

## Development

```bash
# Exercise the signal path with synthetic signals, without a radio
cargo test --locked -p sdr-radio --test pipeline_test

# Run the workspace tests with the default backend
cargo test --locked --workspace

# Include the WEFAX widget tests on a virtual display, as in CI
xvfb-run -a cargo test --locked --workspace --features sdr-ui/gtk-tests

# Run formatting, Clippy, tests, dependency policy checks and the advisory scan
cargo install --locked cargo-deny cargo-audit
make lint
```

[Hardware integration tests](tests/hardware_integration.rs) are ignored by default. For offline decoder work, [`sdr-lrpt-replay`](crates/sdr-lrpt/src/bin/replay.rs) accepts raw interleaved I/Q float32 samples at 144 kHz, and [`iq_to_wefax`](crates/sdr-radio/examples/iq_to_wefax.rs) reads an IQ WAV.

## Responsible use and privacy

Follow local rules for receiving, recording and sharing transmissions. Only monitor signals you are authorized to receive. Treat voice transcripts, aircraft messages and recordings as potentially sensitive.

Speech recognition runs locally and the transcript stays in memory. The app uses the network for model downloads, orbital updates, location lookups, RadioReference and local server discovery. Network sources, radio sharing, audio streaming and ACARS forwarding also exchange data when enabled.

| Data | Default location |
| --- | --- |
| Settings and bookmarks | `~/.config/sdr-rs/config.json` and `~/.config/sdr-rs/bookmarks.json` |
| Speech models | `~/.local/share/sdr-rs/models/` |
| Orbital elements | `~/.cache/sdr-rs/tle/` |
| Audio, IQ and decoded images | `~/sdr-recordings/` |

See [SECURITY.md](SECURITY.md) for reporting security issues.

## License and credits

SDR-RS started as a Rust port of Alexandre Rouma's [SDR++](https://github.com/AlexandreRouma/SDRPlusPlus). The RTL-SDR driver is based on [librtlsdr](https://github.com/steve-m/librtlsdr).

SDR-RS is licensed under [GPL-2.0-or-later](LICENSE). The [capture gallery](images/README.md) and [test recordings](crates/sdr-dsp/tests/data/README.md) have separate attribution and usage notes.
