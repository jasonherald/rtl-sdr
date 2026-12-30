# Receive your first ISS SSTV image

SDR-RS can decode slow-scan television (SSTV) from the International
Space Station, show the picture as it arrives and save it as a PNG.
You need two things to line up. The ISS must pass over your location
while an [ARISS SSTV event](https://www.ariss.org/upcoming-sstv-events.html)
is on the air.

The Linux app's ISS preset uses **437.550 MHz**, **NFM** and an
**18 kHz** channel with Doppler tracking. Check the announcement for
your event before setting up. If it lists a different downlink, use
[manual SSTV mode](#manual-sstv-mode).

## What you'll see

![Sputnik slide received from the ISS on October 2, 2026](../../images/sstv/sstv-ISS-ZARYA-2026-10-02-182949/img0.png)

This 320 × 240 image came from an October 2026 pass. The viewer shows
the detected mode and fills in the picture from top to bottom.
**Robot 36** sends a picture in about 36 seconds. **PD120**, **PD180**
and **PD240** take roughly two, three and four minutes respectively.
The decoder also supports Scottie 1 / 2 / DX, Martin 1 / 2, other
Robot modes and Wraase SC-2 120 / 180.

## Knowing when to listen

Check the [ARISS event calendar](https://www.ariss.org/upcoming-sstv-events.html)
for the start and end times in UTC, downlink frequency, mode and
transmission schedule. The [ISS station status page](https://www.ariss.org/current-status-of-iss-stations.html)
lists planned radio shutdowns.

A pass prediction tells you when the ISS will be in range. The app
doesn't check the ARISS event calendar, so auto-record can tune to a
silent pass. Even during an event there can be long gaps. For example,
[Series 32 in May 2026](https://www.ariss.org/press-releases/archives/05-2026)
used Robot 36 at 437.550 MHz, with 36 seconds of transmission followed
by two minutes of silence. Give the receiver time to catch the next
image header.

## Antenna

For 437.550 MHz, start with a 70 cm antenna or a dual-band 2 m / 70 cm
whip. Give it a clear view of the sky along the pass. Try a high pass
first and adjust the antenna's orientation if the signal fades.

If you've been receiving Meteor at 137 MHz, check the entire path
between the antenna and receiver. A filter such as the
[SAWbird+ NOAA](https://www.nooelec.com/store/sdr/sdr-addons/sawbird/sawbird-retail/sawbird-plus-noaa.html)
passes a narrow band around 137.5 MHz and strongly attenuates the
437.550 MHz downlink. Turn off bias-T before changing the antenna
connection. Bypass the 137 MHz filter and leave bias-T off for a
directly connected passive antenna.

A 70 cm preamplifier that takes its power from the cable is the
exception. Auto-record never switches bias-T. If playback is already
running when the pass begins, the antenna power stays as it is. If
auto-record has to start playback, the receiver gets power only from
a setting saved for that receiver: a specific **Airspy Unit**, or an
RTL-SDR whose USB serial is readable and unique among the connected
dongles. An Airspy on **First available**, or a dongle that SDR-RS
cannot tell apart, starts with bias-T off. So select the specific
receiver and switch **Bias-T** on before you leave the app running.
See the Bias-T notes in
[Getting started](getting-started.md#what-you-bought-and-what-it-does).

## Choosing which passes to record

To record ISS passes, enable **Auto-record satellite passes** and check
**SSTV** under **Record protocols**. Outside an event window, uncheck
**SSTV** to skip ISS passes while leaving Meteor LRPT enabled.

The eye menu on any ISS pass lets you include or exclude that satellite
regardless of the protocol checkbox. Select **Use protocol setting** to
clear the override. The master switch and minimum elevation still apply.
Excluding the ISS while the receiver is switching over cancels both the
queued image capture and its optional WAV. A recording already in
progress continues until the pass ends.

## Your first pass

### 1. Set your ground station

Open **Satellites** with `Ctrl+7`. Enter your US ZIP code or latitude
and longitude. The app uses orbital elements (TLEs) from CelesTrak
to predict passes and calculate Doppler shifts. It refreshes stale
data automatically. If the ISS is missing, check **Last refreshed**
and use the refresh button.

### 2. Choose a pass and arm the recorder

Find **ISS (ZARYA)** in the upcoming passes and check that it falls
within the event window. Turn on **Auto-record satellite passes**.
Set **Quality threshold** to a tier the pass's peak elevation meets.
This switch also arms eligible Meteor-M passes.

To keep a recording for later analysis, enable **Also save audio
(.wav) — SSTV only** before the pass starts. This saves demodulated
audio even if the decoder never completes a picture. The desktop
app's **File** source expects IQ samples, so opening the audio WAV
there won't replay the pass.

### 3. Watch the live viewer build

About five seconds before acquisition of signal (AOS), the recorder
tunes to the ISS preset, enables **Doppler tracking**, opens the
**ISS SSTV** viewer and clears the previous picture. The status bar
shows the live frequency correction. At 437.550 MHz the Doppler shift
can approach ±10 kHz, enough to move the signal out of the narrow
channel without tracking.

The subtitle starts at **Waiting for VIS**. VIS is the header that
identifies the SSTV mode. When the decoder recognises a header, the
subtitle changes to the mode name, such as **Robot 36**, and decoding
starts automatically.

A fade can wipe out the header. Once the decoder has identified a
mode, it remembers it across passes until the app closes. It can then
recover some images using that mode. For example, after a PD120 image
you might see either of these subtitles.

- **PD120 (VIS lost, assumed)** means the decoder heard a header but
  couldn't read its mode bits.
- **PD120 (no VIS, from sync)** means it recognised the rhythm of the
  line-sync pulses without hearing a header.

An image found from sync starts at the first line the decoder heard
and still runs for a full image's length. Joining mid-transmission can
leave noise at the bottom or cause the decoder to miss the next header.

**Pause** holds the display while new rows continue to accumulate.
**Export PNG** uses the latest buffered rows even while paused.
**Clear** discards the live picture. Completed frames already queued
for automatic saving survive a clear or a closed viewer.

### 4. Find your files after the pass

At loss of signal (LOS), the recorder restores the previous tuning
and Doppler setting. Look in `~/sdr-recordings/` for files named with
the satellite and the local recording start time. For example, a pass
with two pictures and audio enabled would produce these files.

```text
sstv-ISS-ZARYA-2026-10-02-182949/img0.png
sstv-ISS-ZARYA-2026-10-02-182949/img1.png
audio-ISS-ZARYA-2026-10-02-182949.wav
```

The viewer normally closes after a successful save. If the current
save fails, the viewer stays open. If there are no images to save, the
recorder skips the image directory. The optional WAV can still be present.

### Replay recorded audio

From the source checkout, run the offline decoder on one or more
demodulated 32-bit float audio WAV files. Choose a fresh output path
for each run. The tool leaves the recordings alone.

```bash
cargo run --release -p sdr-radio --example sstv_decode_wav -- \
  target/iss-replay ~/sdr-recordings/audio-ISS-ZARYA-*.wav
```

Each recording starts with a fresh decoder. The table shows the
number of headers, decoded lines, partial lines, complete images and
noise rejections. Look under the recording's name in the output
directory for PNGs. An incomplete picture ends at the last row
received. The tool skips empty directories and refuses to overwrite
an existing image.

For a known Robot 36 event, add `--robot36` immediately before the
output path to try recovery without a readable first header. A
confirmed header still selects its own mode. See the
[Series 32 replay results](../research/sstv-series-32-replay.md)
for a comparison.

## Changing the event frequency

If the event uses a different downlink, you can
[override the ISS preset](satellite-tuning.md) before starting the app.
That also updates automatic tuning and Doppler tracking for the event.

## Manual SSTV mode

You can listen without arming auto-record. Open the viewer before the
transmission so it can show the picture as it arrives.

1. Select **NFM**, tune to the announced frequency and press **Play**.
   For the ISS preset use 437.550 MHz with an 18 kHz channel.
2. For a pass on the catalog frequency, enable **Doppler tracking**
   in **Satellites** and confirm that the status bar shows a correction
   during the pass. If an event uses a different frequency, such as
   the legacy 145.800 MHz downlink, follow the signal manually.
3. Press `Ctrl+Shift+V` to open or raise the **ISS SSTV** viewer.
   The decoder listens to NFM audio automatically. Switching to USB,
   WFM or another demodulation mode stops feeding it audio.
4. Use **Export PNG** before the next image replaces the one you want.
   A toast shows the saved path, typically
   `~/sdr-recordings/sstv-YYYY-MM-DD-HHMMSS.png`. Manual listening
   doesn't schedule an end-of-pass save.

## Troubleshooting

### The pass was scheduled but the receiver didn't tune

Check **Auto-record satellite passes**, the **Quality threshold** and
the ground-station coordinates. Confirm the pass is still listed after
refreshing the TLEs.

### The viewer stayed at “Waiting for VIS” or no PNGs appeared

- Check the event time, frequency and transmitter duty cycle. A pass
  can start between images or end before a picture completes.
- Check the antenna and bypass any 137 MHz filter for a UHF pass.
- Watch the signal in the waterfall. If it drifts out of the channel,
  check the Doppler readout, ground station and ISS orbital data.
- A first image needs a readable VIS header. After that, leaving the
  app running across passes lets the decoder try the last known mode.

### The picture is noisy, incomplete or striped

Weak signals and missed sync pulses can distort the image. A frame
whose line-sync pulses never lined up may be rejected as noise. Keep
the audio for inspection and try another pass with a clearer path to
the satellite.

If you're checking the application log, look for `SSTV pass summary`
when the decoder resets. The app emits the summary only if it saw an
event. `vis_count` counts readable headers, `vis_fallback_count` and
`sync_start_count` count recovery attempts, and `lines_decoded` counts
decoded lines. `image_complete_count` includes completions subsequently
rejected as noise, recorded in `noise_images_dropped`. A zero VIS count
alone doesn't establish that the transmitter was silent.

### A PNG save failed

Check free space and write permissions under `~/sdr-recordings/`.
The app keeps failed automatic batches in memory for another attempt
at the next SSTV pass save. If the picture is still visible, fix the
directory problem and use **Export PNG** before clearing or closing
the viewer.

## Next steps

- Share your received image in the [ARISS SSTV Gallery](https://ariss-usa.org/ARISS_SSTV/).
- Try [Meteor-M LRPT](lrpt-reception.md) for weather imagery.
- Decode an archived [NOAA APT recording](../../README.md#try-it-without-a-radio).
