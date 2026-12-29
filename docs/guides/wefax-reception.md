# Receive HF weather charts with SDR-RS

Weatherfax (WEFAX) stations send maps over shortwave, one line at a time.
For a first chart, pick a frequency just before a scheduled transmission
and stay there. If you don't know which band is coming through, use
**Scan now** for one chart or **Auto-catch WEFAX** for continuous reception.
Completed charts save automatically as PNGs.

## Set up the receiver

You need an antenna suitable for HF and a receiver that covers the station's
frequency. Stop the regular **Scanner** before tuning. It shares the receiver
with WEFAX. You can browse the timetable while the scanner runs.

1. Open **General** (`Ctrl+1`) and select the receiver under **Source**.
2. Set **Upconverter Offset** for your hardware. For a receiver that tunes
   HF directly, leave it at **0 MHz**. For an Airspy R2 or Mini with a
   [SpyVerter R2](https://airspy.com/spyverter-r2/), enter **+120 MHz**.
   SDR-RS adds this value at the tuner. For Boston on 4.235 MHz, the
   display stays at 4.235 MHz and the Airspy tunes to 124.235 MHz.
   Without the offset, an Airspy refuses every fax frequency as below
   its 24 MHz limit.
   The offset is shared across Airspy, RTL-SDR and `rtl_tcp`. For a remote
   receiver, enter the offset for the converter at that receiver. Use
   **0 MHz** if the server already applies the correction. In Listen
   mode, the server controls tuning and the local offset is unused.
   File playback and raw network streams have no tuner to adjust.
3. **Bias-T** supplies power over the antenna cable. Enable it only for a
   connected device designed to receive that power, such as a SpyVerter
   powered through the Airspy. Leave it off for an externally powered
   converter. Switch it off before disconnecting the converter.
   For unattended reception, choose the specific **Airspy Unit** and
   set **Bias-T** for that receiver. **First available** always starts
   with bias off and requires a live toggle after each **Play**.
4. For distance estimates, set **Ground Station** in **Satellites**
   (`Ctrl+7`). WEFAX uses the coordinates to sort fixed transmitters.
   You can skip orbital data and pass prediction.

## Try one chart from Boston

1. Open **WEFAX** (`Ctrl+0`). Under **Fax stations**, select
   **NMF Boston — 4235 kHz** a little before **02:30 UTC**. This sets
   the frequency and selects WEFAX mode. Press **Play** if stopped.
2. The [Boston schedule](https://www.weather.gov/media/marine/rfax.pdf#page=24)
   (checked in December 2026) lists a test pattern at 02:30Z and a
   preliminary surface analysis at 02:33Z. If 4235 kHz is quiet, try
   6340.5 or 9110 kHz before the next chart starts.
3. Watch **WEFAX Chart** (`Ctrl+Shift+F`). During **Phasing** the decoder
   looks for the repeating pulse that marks the left edge. During
   **Imaging** it draws two lines per second. Give the chart several
   minutes to finish.

**Tune the published frequency.** WEFAX mode applies the 1.9 kHz USB
adjustment internally. Subtracting it again moves the signal out of the
decoder's passband. The upconverter setting is independent of this adjustment.

The station list uses the following assigned frequencies. Some channels
carry only part of a station's daily schedule.

| Station | Frequencies in kHz |
| --- | --- |
| NMF Boston | 4235, 6340.5, 9110, 12750 |
| NMG New Orleans | 4317.9, 8503.9, 12789.9, 17146.4 |
| NMC Point Reyes | 4346, 8682, 12786, 17151.2, 22527 |
| NOJ Kodiak | 2054, 4298, 8459, 12412.5 |

For stations outside the list, turn off auto-catch, select **WEFAX** in
the header and tune manually. For example, the
[Japan Meteorological Agency's JMH schedule](https://www.data.jma.go.jp/common/177jmh/JMH-ENG.pdf)
(checked in December 2026) lists 3622.5, 7795 and 13988.5 kHz.
**No schedule available** means the frequency has no built-in timetable.
The decoder still runs.

## Let auto-catch find a signal

With playback running, select **Auto (nearest)** under **Station** to
search all four stations, or choose one station to search just its
frequencies.

- **Scan now** requests each selected frequency once. After the first
  completed chart or the end of the list, SDR-RS restores the original
  frequency, mode, bandwidth and VFO offset. **Cancel scan** returns
  early and discards an unfinished chart. A satellite recording ends a
  single scan and restores the original tune when the pass ends.
  With `rtl_tcp`, use a live connection with tuner control. If the
  connection drops, reconnect and start a new scan. The protocol
  confirms only that the client wrote the command. If no chart decodes,
  check the server log for tuning errors, including converter offsets
  that put a channel outside the tuner's range.
  Saving runs in the background. If it fails, check that the output
  folder is writable and choose **Retry save** in the notification.
  The notification retains the most recent failed chart until you
  dismiss it or close the app.
- **Auto-catch WEFAX** stays on a working channel for more charts and
  repeats the search when it reaches the end of the list.

Watch **State** to follow reception.

- **Scanning** tries scheduled channels first, nearest stations first within
  each group. Other channels stay in the rotation.
- **Signal found** holds the first likely fax and checks for a chart.
  A steady tone alone won't trigger a hold. The detector also looks
  for changes in the pitch of the fax signal.
- **Imaging** keeps the receiver on the channel to draw the chart. A
  uniform part of the chart can sound like a steady tone. The receiver
  stays tuned through it. A sustained signal loss can restart the scan.
- **Paused — satellite recording** means the satellite recorder has taken
  over the receiver. The unfinished chart is discarded. Scanning resumes
  after a successful return tune if playback and auto-catch are still on.

Auto-catch takes the first usable signal. It doesn't compare signal strength
across the whole band. **Scheduled now** comes from the
[offline timetable](../../crates/sdr-sat/src/wefax_stations/timetables.rs).
Use **State** to check actual reception. **Next chart** shows the upcoming
product and its transmission time in UTC. During a scan it follows the
station choice. Once locked or manually tuned, it follows that frequency.

Turn off auto-catch to restore your previous tune. Selecting a row under
**Fax stations** also ends the scan and keeps the channel you picked.
Stopping playback turns auto-catch off. Before returning to a direct
antenna connection, switch off **Bias-T** and reset **Upconverter Offset**
to **0 MHz**.

## Keep the chart

As lines arrive, **Live chart** shows a preview and line count in the
WEFAX panel. Select the thumbnail to open the full viewer. The preview
keeps updating when the viewer is paused or closed.

Completed charts save to `~/sdr-recordings/wefax-YYYY-MM-DD-HHMMSS.png`.
Filenames use local time. Saves in the same second get a numeric suffix.
Closing the viewer leaves reception and automatic saving active.

**Recent captures** lists the last five successful saves in this session,
newest first. This includes manual exports and successful retries. Select
a row to open the verified PNG in a separate SDR-RS window. Toggle **Actual
size** to inspect the chart at full resolution or fit it to the window.
If the file is missing or has changed, the panel shows an error. Older files
stay in the recordings folder after they leave the list or you restart SDR-RS.

- **Pause** freezes the display while new lines accumulate. Resume to catch up.
- **Export PNG** saves the buffered chart, including a partial image. Use it
  before retuning, stopping playback or clearing a chart you want to keep.
- **Clear** empties the current buffer. Previously saved files stay on disk.

See [a surface analysis received from Boston](../../images/wefax/wefax-2026-09-27-041340.png)
and [other received charts](../../images/README.md).

## Troubleshoot reception

- **The panel says Idle while the chart grows.** The panel shows auto-catch
  activity. For manual reception, follow the viewer's status instead.
- **The image starts halfway across the page.** A manual tune in the middle
  of a chart can start drawing after 40 seconds of continuous fax signal.
  Stay tuned for the next phasing sequence to align the left edge.
- **Vertical lines lean.** Tune before the start. The decoder estimates
  drift from a sustained run of clear phasing pulses. With too few reliable
  pulses it keeps the standard 120 lines per minute.
- **The scanner or auto-catch cannot start.** Turn off the other scanner
  and check for an active satellite recording.

## Check the decoder without a radio

From the repository root, decode the bundled surface chart. This uses
demodulated audio and leaves your receiver alone.

```bash
cargo run --locked -p sdr-dsp --example wefax_decode_wav -- \
  crates/sdr-dsp/tests/data/wefax_surface_48hr_11025hz.wav target/wefax.png --sync
```

Expect an **1809 × 893** PNG. The [recording](../../crates/sdr-dsp/tests/data/README.md)
ends before its WAV header says it does, so a truncation warning is expected.
The app's **File** source takes two-channel IQ recordings. Use the command
above for a mono weatherfax audio recording.
