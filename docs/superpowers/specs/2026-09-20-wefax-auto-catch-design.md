# WEFAX Auto-Catch — Design

The auto-catch feature from #913 shipped in #917. It uses the automatic
subcarrier offset from #911 and the product schedule from #950. See the
[WEFAX reception guide](../../guides/wefax-reception.md) for a walkthrough.

## Goal

Find an active weatherfax broadcast across several HF channels, hold it
long enough to decode a chart and save the result. Keep the receiver
available for manual tuning when auto-catch is off.

## Non-goals (v1) → deferred to #914

- User-editable / custom stations. v1 is a fixed built-in catalog.
- A user control for drawing partial charts. The decoder has an automatic
  fallback for sustained fax reception without phasing.
- Day/night band-propagation hint for geo-ranking.
- Embedded thumbnail preview, session "recent captures" list, manual "scan now"
  button in the panel.

## Architecture

The regular scanner uses audio squelch to decide when to stay on a
channel. WEFAX needs to distinguish a fax subcarrier from static and
other signals in the same passband. Its dedicated `WefaxCatcher` consumes
the detector's presence flag and the decoder's state.

The GTK timer calls `WefaxCatcher::tick` every 500 ms with a `TickCtx`.
The state machine returns actions without performing I/O.
`interpret_wefax_action` applies them through the normal tune path,
opens the viewer or shows a notification.

### Flow

```text
Idle       → Scanning on enable
Scanning   → Locked on the first fax presence, otherwise hop after ~1.5 s
Locked     → Imaging when the decoder starts drawing
           → Scanning on timeout, starting with the next channel
Imaging    → Locked on Stopped, giving the same channel another chance
           → Scanning after sustained loss of fax presence
Any state  → Idle on disable
```

## Components

### 1. Station catalog (`sdr-sat`)

The built-in catalog in `sdr-sat` covers 17 assigned RF frequencies across
NMG New Orleans, NMF Boston, NMC Point Reyes and NOJ Kodiak. The daily UTC
schedule is stored locally for offline use. See [NWS Worldwide Marine
Radiofacsimile Broadcast Schedules, section III](https://www.weather.gov/media/marine/rfax.pdf)
and the individual station sheets linked in `wefax_stations/timetables.rs`.

Each `WefaxStation` contains `WefaxChannel` entries. Channels share recurring
`DailyWindow` blocks only when they carry the same transmissions. Each block
contains `ScheduledProduct` entries with UTC start times and product names.
The last published time is a start, so allow ten minutes for that chart.
Blocks may cross midnight. Seasonal slots can carry alternate products.

The catcher ranks scheduled channels first, retaining nearest-first order
within each group. It rebuilds the order after each rotation. A lock continues
across window boundaries, and off-schedule channels remain eligible.

For #913, we agreed to hold the first channel with detected fax activity
in that order. This replaces the proposed signal-to-noise ratio (SNR)
ranking in step 2. Comparing every channel could miss the phasing
sequence that aligns the chart. If the lock times out, scanning resumes
at the next candidate.

For a channel, `is_active` checks the half-open broadcast windows.
`next_window_start` and `next_product` include a start exactly at the
requested instant and roll over to the following UTC day as needed.

### 2. Fax-presence detector (`sdr-dsp`)

A pure DSP block that answers "is a WEFAX signal on this channel right now?",
run on the same pre-gate WEFAX demod audio the decode tap already uses.

The detector compares mean Goertzel power inside the 1500–2300 Hz band
with power outside it. It also checks how strongly the most energetic
in-band probe stands out from the mean. A steady carrier can pass both
tests, so the detector also checks for FM variation (#914).

At 48 kHz, acquisition requires 12 consecutive tonal blocks (256 ms).
The detector averages the instantaneous frequency over 256 samples at
a time. It looks for a swing of at least 40 Hz in the last 11 blocks,
excluding the first block because it can mix static with a new carrier.
Two consecutive estimates must support each end of the swing.

Once acquired, the signal stays present through uniform chart regions.
Only 22 consecutive blocks failing the energy or tonality check (about
470 ms at 48 kHz) clear the carrier and require a new sweep to acquire.
Retuning also clears both decisions.

The decoder uses carrier presence independently for its 40-second
unaligned start and 90-second gap timers. Until the first image starts,
`DspToUi::WefaxPresence(bool)` reports the stricter auto-catch decision.
Then it follows the carrier through fades and between charts on that
channel. This lets a uniform signal returning before the lock timeout
keep the receiver tuned for the next chart. Each scan candidate resets
the decoder and must qualify again.

Other modulated signals may still pass. The catcher moves on after about
eight seconds without evidence of phasing. Seeing phasing extends the
wait for imaging to at most a minute. The decoder itself can start an
unaligned chart after 40 seconds of continuous presence, which is useful
when manually tuned to a transmission already in progress.

### 3. `WefaxCatcher` state machine (`sdr-ui/src/sidebar/`)

- Enabling auto-catch saves the frequency, mode, bandwidth and VFO
  offset. Disabling it or stopping playback restores those settings.
- Auto-catch owns the VFO while enabled. Picking a **Fax stations** row
  cancels auto-catch and tunes directly to the selected channel.
- The scanner and auto-catch are mutually exclusive. A confirmed satellite
  recording takes priority. Auto-catch can resume after the return tune
  succeeds if it is still enabled and playback continues.
- A completed chart saves through `WefaxImageComplete` in both manual and
  automatic reception. The catcher's `SavePng` action causes no second write.
- **Reset the decoder between channels** so channel A's phasing/partial image
  never bleeds into channel B.
- Each pass through the candidate list refreshes the station selection
  and schedule. An empty list returns to Idle with a notification.

### 4. WEFAX activity panel (`sdr-ui/src/sidebar/`)

Open the **WEFAX** activity with `Ctrl+0`.

- **Auto-catch WEFAX** starts and stops the scan.
- **Station** defaults to **Auto (nearest)**. Selecting a station limits
  the rotation to that station's channels.
- **Status** shows the catcher state and the next scheduled UTC time and
  product. A lock or manual tune selects a specific channel. Otherwise the
  readout uses the pinned station or the earliest product across all stations.
- **Fax stations** lists the distance, band hint and scheduled activity or
  next transmission for each frequency, even with auto-catch off.
- **WEFAX Chart** opens on mode selection or imaging start. Use
  `Ctrl+Shift+F` to bring it back.

## Error handling

- If no channel has fax activity, the catcher continues scanning.
- If the decoder fails to initialize, `wefax_init_failed_at_rate` prevents
  repeated attempts at the same sample rate.
- A failed satellite takeover leaves the chart intact if the source
  retains or restores the original frequency. A failed return tune stops
  playback. During a temporary RTL-TCP outage the receiver can queue the
  original frequency for reconnect and hold WEFAX until a live write succeeds.

## Testing

- State machine tests cover rotation, false locks, signal loss, chart
  completion and tune restoration.
- Detector tests replay an NMF recording at its original 12 kHz and at
  48 kHz. They also cover phasing pulses, sweeps, steady carriers and
  synthetic noise. Catalog tests check distance and UTC boundaries.
- With `sdr-ui/gtk-tests` enabled, GTK tests cover the 17 picker rows,
  timetable updates, source stops, satellite handoff, viewer pause
  and PNG export.

## Implementation map

- [Signal detection](../../../crates/sdr-dsp/src/wefax/presence.rs)
- [Station catalog and schedule](../../../crates/sdr-sat/src/wefax_stations.rs)
- [Controller and DSP events](../../../crates/sdr-core/src/controller/wefax.rs)
- [Scan state machine](../../../crates/sdr-ui/src/sidebar/wefax_catcher.rs)
- [Activity panel](../../../crates/sdr-ui/src/sidebar/wefax_panel.rs)
- [GTK timer and tuning](../../../crates/sdr-ui/src/window/wefax/mod.rs)
- [Action handling](../../../crates/sdr-ui/src/window/wefax/catcher.rs)
- [Satellite handoff](../../../crates/sdr-ui/src/window/wefax/handoff.rs)
