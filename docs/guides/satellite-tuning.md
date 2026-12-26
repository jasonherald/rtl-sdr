# Override a satellite downlink

If an event announcement lists a different downlink from the one in
**Satellites**, you can update the preset for that event. The Linux app
reads the settings once on startup. The pass list, its play button,
desktop notification **Tune** button, scheduled recordings and Doppler
tracking all use the same settings.

1. Quit the app completely, including the tray instance.
2. Open `~/.config/sdr-rs/config.json` (or
   `$XDG_CONFIG_HOME/sdr-rs/config.json` if set). Merge the
   `satellite_overrides` object below into the existing top-level object.
   Keep your other settings.
3. Restart, open **Satellites** with `Ctrl+7` and find the next pass.
   Check the **Override active** line for the expected frequency and
   channel bandwidth.

For an ARISS SSTV event announced on 145.800 MHz, this example changes
the ISS downlink and keeps its preset channel bandwidth.

```json
{
  "satellite_overrides": {
    "25544": {
      "downlink_hz": 145800000,
      "note": "ARISS SSTV event on 2 m"
    }
  }
}
```

Use the satellite's decimal NORAD number as the key. All fields are
optional. Enter whole numbers in Hz for `downlink_hz` and
`bandwidth_hz`. For example, to request a 38 kHz NFM channel, add
`"bandwidth_hz": 38000` alongside the downlink. The optional `note`
is for your records. A note has no effect on tuning or dates.

| Satellite | NORAD number | Accepted downlink (MHz) | Channel bandwidth (Hz) |
| --- | --- | --- | --- |
| ISS (ZARYA) SSTV | 25544 | 144–148 or 430–440 | 1,000–50,000 |
| METEOR-M2 3 / 4 LRPT | 57166 / 59051 | 137–138 | Fixed at 144,000 |
| AO-7 | 7530 | 144–148 or 420–450 | 500–12,000 |
| SO-50 / PO-101 | 27607 / 43678 | 144–148 or 420–450 | 1,000–50,000 |

The ranges reflect the app's tuning checks. Confirm the actual channel
with the event organizer or satellite operator. Invalid or omitted
fields fall back to their individual presets. A valid frequency still
applies if the bandwidth is invalid. Unknown satellites are skipped.
Changing tuning leaves each satellite's receive mode, decoder and
recording eligibility unchanged.

Overrides have no expiry. After the event, quit the app, remove the
satellite's entry and restart to restore the built-in preset.
