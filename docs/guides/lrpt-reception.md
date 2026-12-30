# Receive your first Meteor-M LRPT pass

The app can follow a predicted pass and save the images automatically.
For a first attempt, use a 137 MHz antenna with a clear view of the sky
and choose a pass that rises well above nearby buildings. If you already
have a V-dipole for NOAA APT, you can use it here. See the
[antenna setup](apt-reception.md#antenna) and
[FM broadcast notch filter](apt-reception.md#fm-broadcast-notch-filter)
sections for help with reception.

## Choose a pass

Open **Satellites**, set your ground station using your US ZIP code or
coordinates, and refresh the orbital elements in **TLE Data**. Look for
one of these entries in **Upcoming Passes**.

| Catalog entry | NORAD ID | Downlink | Bandwidth | Expected channel IDs |
| --- | --- | --- | --- | --- |
| METEOR-M2 3 | 57166 | 137.900 MHz | 144 kHz | 64, 65, 66 |
| METEOR-M2 4 | 59051 | 137.900 MHz | 144 kHz | 64, 65, 68 |

The table shows the app's tuning presets. A pass prediction tells you
when a satellite should be in view. It cannot tell you whether the
transmitter is on or which channels it will send. The older METEOR-M 2
(NORAD 40069) is absent from the scheduler.

## Record automatically

Under **Record protocols**, leave **LRPT** checked for both Meteor
satellites. To skip one, open the eye menu on any of its upcoming
passes and choose **Exclude satellite**. **Include satellite** lets
you record just that satellite even with **LRPT** unchecked.
**Use protocol setting** clears the override. The bell controls
alerts independently. If you exclude a satellite while the receiver
is switching over, the queued recording is cancelled. A recording
already in progress continues until the pass ends.

1. Enable **Auto-record satellite passes**. For colour images, also
   enable **Save false-colour composites — LRPT only**. The audio
   recording option does not apply to LRPT.
2. Leave the app running. About five seconds before acquisition of
   signal (AOS), the recorder tunes to the satellite, selects **LRPT**,
   sets the 144 kHz filter, centres the VFO and opens the viewer.
   **Silence is normal.** LRPT decodes digital samples directly.
3. Watch the viewer's channel selector. It offers composite recipes
   immediately. Individual channel IDs (APIDs) appear as image data
   arrives. Pick an APID to inspect its greyscale image. The first
   decoded channel is a good place to check reception.
4. At loss of signal (LOS), the recorder restores the previous radio
   settings and saves the available images. You can close the viewer
   during reception without ending the automatic recording.

Auto-record never switches **Bias-T**. If playback is already running
when the pass begins, the antenna power stays as it is. If auto-record
has to start playback, the receiver gets power only from a setting
saved for that receiver: a specific **Airspy Unit**, or an RTL-SDR
whose USB serial is readable and unique among the connected dongles.
An Airspy on **First available**, or a dongle that SDR-RS cannot tell
apart, starts with Bias-T off. If an amplifier or filter at the
antenna takes its power from the cable, select the specific receiver
and switch **Bias-T** on before you leave the app running. Keep it off
for equipment with its own supply. See the Bias-T notes in
[Getting started](getting-started.md#what-you-bought-and-what-it-does).

Look under `~/sdr-recordings/` for a folder named like
`lrpt-METEOR-M2-4-2026-10-01-154655/`. Each decoded channel has its own
PNG, such as `apid64.png`. The save notification reports the result.
The automatic viewer closes after a successful save or an empty pass.
An empty pass creates no image directory.

[View a real Meteor-M2 4 channel 64 image from this project](../../images/lrpt/lrpt-METEOR-M2-4-2026-10-01-154655/apid64.png)

## Choose a colour composite

A recipe can appear in the selector before its image is available.
All three source channels must contain pixels. The automatic recorder
skips recipes that lack a required channel.

| Viewer recipe | Red APID | Green APID | Blue APID |
| --- | --- | --- | --- |
| Natural colour (123) | 66 | 65 | 64 |
| False-colour IR (124) | 68 | 65 | 64 |
| Thermal IR (243) | 65 | 68 | 66 |

For example, a pass with 64, 65 and 68 supports **False-colour IR (124)**
alone. Both other recipes require 66. A pass with 64, 65 and 67 still
produces three greyscale images even though no recipe matches.

## Tune manually

Start the receiver, select **LRPT**, tune to **137.900 MHz** and
press **Ctrl+Shift+L** to open or raise the viewer. The receive filter
stays at 144 kHz. You can still move the centre frequency. The decoder
uses OQPSK with differential decoding for both catalog entries.

Use **Export PNG** to save the selected channel or composite. Closing
the viewer leaves the decoder running. Stop the source to finish the
pass. If the stopped image is available, you can reopen the viewer and
export it before the next pass supplies fresh data. Check the channel
selector again after a pass change.

## Replay a recording

For interleaved 32-bit floating-point I/Q at **144,000 complex samples
per second**, run the following from the repository root.

```sh
cargo run --release -p sdr-lrpt --bin sdr-lrpt-replay -- pass.iq output
```

The default is `oqpsk-diff`. Choose `oqpsk` explicitly for a recording
without differential precoding. The optional mode comes after the output
directory. Use `soft-diff` or `soft` only for interleaved signed 8-bit
soft symbols. Wideband receiver captures need tuning and resampling
before IQ replay.

The command writes `ch<APID>.png` files and an RGB composite when
channels 64, 65 and 66 are present. Its output names and composite
options differ from those of the desktop recorder.

## Troubleshooting

- **Only composite names appear.** No individual channel has decoded yet.
  Check the predicted pass time, receiver frequency and antenna. If strong
  FM stations overload the receiver, try a broadcast FM notch filter.
- **A composite is blank.** Check its three APIDs against the table.
  Switch to a channel that has already appeared.
- **Horizontal gaps appear.** Missing or undecodable packets can leave
  gaps. Compare several channels and check the signal during the pass.
- **A save fails.** Check disk space and write permissions on
  `~/sdr-recordings/`. Inspect the pass folder for files that did save.
  For an automatic recording, reopen the viewer with **Ctrl+Shift+L**.
  Check that any image still visible belongs to the failed pass before
  using **Export PNG**. After a reset, that image may be unavailable.
  Builds with [automatic save recovery](https://github.com/jasonherald/rtl-sdr/pull/974)
  offer **Retry PNG** for up to two failed passes held in memory. Use
  it after fixing the storage problem and before quitting.

For other image modes see the [APT replay guide](apt-reception.md) and
[ISS SSTV walkthrough](sstv-reception.md).
