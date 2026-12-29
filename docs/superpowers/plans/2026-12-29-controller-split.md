# Controller Split (#1112, part 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Bring `handle_command`, `process_iq_block` and every `sdr-core` controller file except the `DspState` constructor under the size limits, by moving code only.

**Architecture:** `handle_command` becomes a short router over eight named command groups; one router function per group calls one handler per command. `process_iq_block` becomes a sequence of stage functions. `controller/source.rs` becomes a directory of files split by concern. No statement changes order and no behaviour changes.

**Tech Stack:** Rust 2024, `sdr-core` crate, `lizard` 1.26 for size checks.

**Spec:** GitHub issue #1112 (part of epic #1020).

This plan is the first of three pull requests for #1112:

1. **This plan:** command dispatch, IQ block stages, file splits in `sdr-core`, and the adapter's `rx/tests.rs`.
2. `DspState` grouped into per-feature sub-states, which brings `DspState::new` under 50 lines. It renames field paths across the controller, so it is kept apart from the moves.
3. `sdr-ui`: `build_window`, `handle_dsp_message`, `window.rs`, `window/dsp_events.rs`.

## Global Constraints

- **Moves only.** A statement may move into a new function or file. It may not be rewritten, reordered or deleted. The one exception is a carve that Codacy requires in a moved function (see below); a carve extracts a block into a helper without changing it.
- **Tests are not edited**, except their `use` paths and the files they live in. Every test that passes on main `4371de5c` passes on the branch, and none is removed.
- **Codacy quality gates** (Lizard, as configured for this repository):
  - function ≤ 50 NLOC. Codacy counts a few lines more than the local tool, so the local target is **≤ 44**.
  - file ≤ 500 NLOC.
  - function parameters ≤ 8.
  - Each task checks its changed files with `uvx lizard -l rust -T nloc=44 -a 8 --warnings_only <files>` and the file sizes with `uvx lizard -l rust <files>`.
- A moved function that is over 44 NLOC in a **new** file is carved in the same task, because Codacy reports it as new code. Functions that stay in their file are not touched.
- No `unwrap()`, `panic!()` or `println!()` in library code. No new `#[allow]` without `reason = "…"`.
- Names that the tests reach through `use super::*` from `controller` stay available there, through `use` lines in `controller.rs`.
- Gates before each commit, each as its own command: `cargo build -p sdr-core`, `cargo test -p sdr-core`, `cargo clippy --all-targets --workspace -- -D warnings`, the two `lizard` checks, `cargo fmt --all -- --check`.
- Stage files by path. Never `git add -A` or `git add .`.
- Nothing is pushed until the maintainer has smoke-tested the installed build.

## Review Focus

The moves keep every test, but these orderings are easy to break and worth a test that pins each one:

1. **A command no router handles.** The compiler must reject a `UiToDsp` variant that is in no group, and a variant that is in a group without an arm in that group's router. Pinned by the design in Task 3 (no wildcard arm anywhere) and checked there by a deliberate compile failure.
2. **VFO failure skips the scanner tick; radio failure does not.** Today a VFO error returns from `process_iq_block` before the sample tick, while a demodulator error falls through to it. Test in Task 5.
3. **Cluster replan runs after the command.** `cluster::before_command` runs before the router and `cluster::start_bookmarks` after it. Covered by existing `tests/cluster/bookmarks.rs` (`edits_replan_after_retiring_the_previous_owner_…`); Task 3 confirms it still passes unchanged.
4. **Sequential scanning is refused while Range Search runs.** The guarded arm becomes an `if` inside a handler. Test in Task 3.
5. **Cleanup order.** Recordings stop before ACARS is disengaged, and ACARS before the source is dropped. The first half is covered by existing `tests/recording_acars.rs`, which Task 4 confirms passes unchanged after the carve. Those tests run without a source, so the second half is pinned by `cleanup_restores_the_pre_acars_tune_before_dropping_the_source` in `tests/command_handlers/teardown.rs`, added after the final review.

---

## File Structure

All paths are under `crates/sdr-core/src/`.

| File | Responsibility |
|---|---|
| `controller.rs` | Constants, thread entry and command loop, module list, `WefaxHandoff`, `DspState` and its constructor. |
| `controller/commands.rs` (new) | Command groups, `handle_command`, one router per group, and the few handlers that combine several modules. |
| `controller/iq_block.rs` (new) | `process_iq_block` and the stages that are not owned by a feature: read, record IQ, front end and FFT, VFO and demodulation. |
| `controller/iq_block/taps.rs` (new) | Wideband decode taps and their statistics (ACARS, Orbcomm). |
| `controller/iq_block/post_demod.rs` (new) | Everything done with a demodulated audio block. Not named `audio.rs`: `controller/audio.rs` already exists. |
| `controller/teardown.rs` (new) | `stop_source`, `cleanup`, `finish_lrpt_image`, the decoder resets. |
| `controller/source.rs` | Module list and re-exports only. |
| `controller/source/{rtl_tcp,open,signal_path,start,tune,rate,settings,switch}.rs` (new) | The former `source.rs`, by concern. |
| `controller/cluster/continuity.rs` (new) | `confirm_stream`, `accept_read` and their helpers, out of `cluster.rs`. |
| `controller/{radio,audio,scanner,bias,lrpt,sstv,wefax}.rs` | Gain the handlers for the commands that were written inline in `handle_command`. |
| `controller/tests/command_handlers/*.rs`, `controller/tests/cluster/*.rs` | Receive tests moved out of the two over-limit test files. |
| `crates/sdr-source-airspy/src/rx/tests/*.rs` | Receive tests moved out of `rx/tests.rs`. |

## Command groups

Every `UiToDsp` variant belongs to exactly one group. Each group is a `macro_rules!` pattern in `commands/groups.rs` (the table is its own file so `commands.rs` stays well under 500 lines). Device settings are two groups, `device` and `tuner`: one router for all 22 measured over the function limit.

| Group macro | Router | Commands |
|---|---|---|
| `source_commands!` | `route_source` | `Start`, `Stop`, `Shutdown`, `Tune`, `TryWefaxTune`, `TrySatelliteTune`, `RestoreSatelliteTune`, `RestoreSampleRates`, `SetSampleRate`, `SetDecimation`, `SetVfoOffset`, `SetConverterOffset` |
| `device_commands!` | `route_device` | `SetSourceType`, `SetNetworkConfig`, `SetRtlTcpClientConfig`, `SetFilePath`, `SetFileLooping`, `SetAirspyUnit`, `RefreshAirspyDevices`, `DisconnectRtlTcp`, `RetryRtlTcpNow`, `RetryRtlTcpWithTakeover` |
| `tuner_commands!` | `route_tuner` | `SetDirectSampling`, `SetOffsetTuning`, `SetRtlAgc`, `SetPpmCorrection`, `RestoreTunerGains`, `SetAirspyGain`, `SetGain`, `SetAgc`, `SetSoftwareAgc`, `SetGainByIndex`, `RestoreBiasPreferences`, `SetBiasTee` |
| `signal_commands!` | `route_signal` | `SetDemodMode`, `SetBandwidth`, `SetSquelch`, `SetSquelchEnabled`, `SetAutoSquelch`, `SetDeemphasis`, `SetNbEnabled`, `SetNbLevel`, `SetFmIfNrEnabled`, `SetWfmStereo`, `SetHighPass`, `SetNotchEnabled`, `SetNotchFrequency`, `SetCtcssMode`, `SetCtcssThreshold`, `SetVoiceSquelchMode`, `SetVoiceSquelchThreshold`, `SetDcBlocking`, `SetIqInversion`, `SetIqCorrection`, `SetFftSize`, `SetWindowFunction`, `SetFftRate`, `SetFftEnabled` |
| `output_commands!` | `route_output` | `SetVolume`, `SetAudioDevice`, `SetAudioSinkType`, `SetNetworkSinkConfig`, `StartAudioRecording`, `StartSatelliteAudioRecording`, `StopAudioRecording`, `StartIqRecording`, `StopIqRecording`, `EnableAudioTap`, `DisableAudioTap`, `EnableTranscription`, `DisableTranscription` |
| `imaging_commands!` | `route_imaging` | `SetLrptImage`, `SetLrptDownlink`, `BeginLrptPass`, `FinalizeLrptPass`, `ClearLrptImage`, `SetSstvImage`, `ClearSstvImage`, `SetWefaxImage`, `ClearWefaxImage`, `ResetWefaxDecoder`, `ResetImagingDecoders` |
| `scan_commands!` | `route_scan` | `SetScannerEnabled`, `UpdateScannerChannels`, `LockoutScannerChannel`, `UnlockScannerChannel`, `InspectRange`, `StartRangeSearch`, `RangeSearch`, `StartBookmarkCluster`, `StartClusterWindow`, `StartClusterScan` |
| `decoder_commands!` | `route_decoder` | `SetAcarsEnabled`, `SetAcarsRegion`, `SetAcarsJsonlEnabled`, `SetAcarsJsonlPath`, `SetAcarsNetworkEnabled`, `SetAcarsNetworkAddr`, `SetAcarsStationId`, `SetOrbcommEnabled` |

**How exhaustiveness is kept.** `handle_command` matches on the eight group macros and has no wildcard, so a new variant fails to compile until it is in a group. Each router matches its own commands by name and ends with `commands_outside!(<group>) => misrouted("<group>")`, where `commands_outside!` expands to the other seven group macros. A router therefore has no wildcard either: a variant that is in its group but has no arm fails to compile. `misrouted` logs an error and is unreachable while `handle_command` routes each group to its own router. A variant listed in two groups is rejected as well: `commands.rs` denies `unreachable_patterns`, which is what the second listing becomes (added after the final review).

`commands_outside!` joins macros with `|`, which `clippy::unnested_or_patterns` reports. `commands.rs` allows that one lint for the module, with the reason.

---

### Task 1: Branch, plan, baseline

**Files:**
- Create: `docs/superpowers/plans/2026-12-29-controller-split.md`

- [ ] **Step 1:** `git switch -c chore/controller-split` from main `4371de5c`.
- [ ] **Step 2:** Record the baseline: `cargo test -p sdr-core` and `cargo test -p sdr-source-airspy` pass; note the test counts. They are the reference for every later task.
- [ ] **Step 3:** Commit the plan.

### Task 2: Split `controller/source.rs` by concern

**Files:**
- Modify: `controller/source.rs` (becomes module list and re-exports)
- Create: `controller/source/rtl_tcp.rs`, `open.rs`, `signal_path.rs`, `start.rs`, `tune.rs`, `rate.rs`, `settings.rs`, `switch.rs`

**Interfaces:**
- Produces: every function that is `pub(super)` in `source.rs` today stays reachable as `source::<name>` with the same signature. Functions that were private and are now called across the new files become `pub(super)` inside `source/`.

Placement:

| File | Functions |
|---|---|
| `rtl_tcp.rs` | `poll_rtl_tcp_connection_state`, `rebuild_rtl_tcp_source`, `reapply_rtl_tcp_rate_and_tune`, `handle_set_rtl_tcp_client_config`, `handle_disconnect_rtl_tcp`, `handle_retry_rtl_tcp_now`, `handle_retry_rtl_tcp_with_takeover` |
| `open.rs` | `rtl_sdr_pre_start_settings`, `airspy_pre_start_settings`, `rtl_sdr_replay_persisted_settings`, `replay_tuner_gain_index`, `create_source_instance`, `configure_initial_tune`, `start_configured_source`, `open_source` |
| `signal_path.rs` | `on_tune_change`, `rebuild_frontend`, `apply_persisted_frontend_settings`, `rebuild_vfo`, `rebuild_vfo_echoing`, `auto_decimation_ratio`, `vfo_reachable_offset_hz`, `handle_set_fft_size`, `handle_set_window_function` |
| `start.rs` | `handle_start`, `start_audio_sink`, `reassert_acars_geometry_post_start`, `acars_reassert_failed`, `send_start_epilogue`, `send_started_device_info`, `send_gain_list`, `handle_stop` |
| `tune.rs` | `stop_if_airspy_lost`, `reject_tune`, `apply_manual_center`, `handle_tune`, `handle_wefax_tune`, `handle_satellite_tune`, `handle_satellite_restore`, `queue_reconnect_restore`, `try_live_tune`, `reset_if_retuned`, `commit_center_tune`, `handle_set_vfo_offset`, `handle_set_converter_offset` |
| `rate.rs` | `handle_set_sample_rate`, `try_set_sample_rate`, `apply_rate_to_frontend`, `handle_set_decimation` |
| `settings.rs` | `handle_set_gain`, `handle_set_gain_by_index`, `handle_set_direct_sampling`, `handle_refresh_airspy_devices`, `handle_set_file_looping` |
| `switch.rs` | `handle_set_source_type`, `auto_disable_acars_for_source_switch`, `restart_after_source_switch` |

- [ ] **Step 1:** Move each function with its doc comment, attributes and the constants only it uses. Move by line range with a script, not by retyping.
- [ ] **Step 2:** `handle_set_source_type` is 50 NLOC and lands in a new file: carve one block into a helper so it is ≤ 44.
- [ ] **Step 3:** Gates. Expected: same test counts as the baseline; no file in `source/` over 500 NLOC; no function over 44 in the new files.
- [ ] **Step 4:** Commit: `Split controller/source.rs by concern`.

### Task 3: Command routing

**Files:**
- Create: `controller/commands.rs`
- Modify: `controller.rs` (remove `handle_command`; add `mod commands;` and `use commands::handle_command;`), `controller/radio.rs`, `controller/audio.rs`, `controller/scanner.rs`, `controller/bias.rs`, `controller/lrpt.rs`, `controller/sstv.rs`, `controller/wefax.rs`, `controller/source/settings.rs`, `controller/source/signal_path.rs`, `controller/source/rate.rs`
- Test: `controller/tests/command_handlers/routing.rs` (new)

**Interfaces:**
- Produces: `pub(super) fn handle_command(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, cmd: UiToDsp)` — same signature as today.
- Each inline arm body becomes a function named `handle_<command in snake case>` in the module that owns the state it touches, taking `state`, `dsp_tx` only if the body sends, and the command's payload. Examples: `radio::handle_set_squelch(state: &mut DspState, level: f32)`, `radio::handle_set_deemphasis(state, dsp_tx, mode)`, `audio::handle_stop_audio_recording(state, dsp_tx)`, `source::handle_set_ppm_correction(state, dsp_tx, ppm)`, `lrpt::handle_begin_lrpt_pass(state, image, from_wefax)`.
- Arms that call into more than one module become private functions in `commands.rs`: `tune`, `set_vfo_offset`, `set_converter_offset`, `select_source`, `set_acars_enabled`.
- `scanner::handle_scanner_switch(state, dsp_tx, enabled)` holds the two `SetScannerEnabled` arms: refuse with "Stop Range Search before scanning bookmarks" when `enabled && cluster::range_active(state)`, otherwise `handle_set_scanner_enabled` and, when disabling, `acknowledge_stop`.

- [ ] **Step 1: Write the failing tests** in `tests/command_handlers/routing.rs`:

```rust
#[test]
fn sequential_scanning_is_refused_while_range_search_runs() {
    // Start a Range Search with the existing cluster test helpers, then:
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    assert!(!state.scanner.is_enabled());
    assert!(drain(&rx).iter().any(|event| matches!(
        event,
        DspToUi::Error(message) if message == "Stop Range Search before scanning bookmarks"
    )));
}

#[test]
fn one_command_from_each_group_reaches_its_handler() {
    // Eight commands, one per group, each with an effect visible in state:
    // Shutdown (shutdown_reply), SetFilePath (file_path),
    // SetPpmCorrection (ppm_correction),
    // SetSquelchEnabled (radio), SetVolume (volume), ClearSstvImage
    // (sstv_image), UpdateScannerChannels (scanner_channels),
    // SetAcarsStationId (acars_outputs or its ack).
}
```

- [ ] **Step 2:** Run them on the unchanged `handle_command`. Expected: both PASS. They pin today's behaviour; they must still pass after the move.
- [ ] **Step 3:** Create `commands/groups.rs` with the eight group macros and `commands_outside!`, and `commands.rs` with `handle_command`, the eight routers, `misrouted` and the five combined handlers. Move each inline arm body into its handler without changing it.
- [ ] **Step 4: Check exhaustiveness by breaking it.** Temporarily remove one variant from a group macro: expected compile error at `handle_command` naming the variant. Restore it. Temporarily remove one arm from a router: expected compile error at that router naming the variant. Restore it.
- [ ] **Step 5:** Gates. Expected: baseline test counts plus six (the two routing tests and four tests of extracted setters no existing test sends); `handle_command` and every router ≤ 44 NLOC; `commands.rs` ≤ 500 NLOC.
- [ ] **Step 6:** Commit: `Route controller commands through per-group routers`.

### Task 4: Teardown module

**Files:**
- Create: `controller/teardown.rs`
- Modify: `controller.rs`

**Interfaces:**
- Produces, unchanged signatures: `stop_source`, `cleanup`, `finish_lrpt_image`, `reset_imaging_decoders`, `reset_wefax_decoder`, re-exported at `controller` scope.

- [ ] **Step 1:** Move the five functions.
- [ ] **Step 2:** Carve `cleanup` (49 NLOC): the ACARS block, from `let mut acars_forced_off` to the `AcarsEnabledChanged(Ok(false))` send, becomes `fn force_acars_off(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>)`, called at the same point. Carve the SSTV block of `reset_imaging_decoders` into `fn reset_sstv_decoder(state: &mut DspState)` if the function is over 44.
- [ ] **Step 3:** Gates. `tests/recording_acars.rs` and `tests/lifecycle.rs` pass unchanged.
- [ ] **Step 4:** Commit: `Move source teardown out of controller.rs`.

### Task 5: IQ block stages

**Files:**
- Create: `controller/iq_block.rs`, `controller/iq_block/taps.rs`, `controller/iq_block/post_demod.rs`
- Modify: `controller.rs`, `controller/scanner.rs`
- Test: `controller/tests/command_handlers/block_flow.rs` (it needs `RecordingSource`, which is private to `command_handlers.rs`)

**Interfaces:**
- Produces: `pub(super) fn process_iq_block(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, fft_shared: &SharedFftBuffer)` — same signature.
- Stages, in call order:
  - `read_block(state, dsp_tx) -> Option<IqBlock>` where `struct IqBlock { count: usize, loss: Option<IqLossSnapshot> }`. `None` means the block ends here (no source, idle, end of stream, read error). Calls `log_pipeline_rates(state)` and `read_failed(state, dsp_tx, &error)`.
  - `cluster::accept_read` (unchanged).
  - `record_iq(state, dsp_tx, &block)`.
  - `run_frontend(state, dsp_tx, fft_shared, block.count) -> Option<usize>`; `None` on a front-end error. Calls `publish_fft(state, fft_shared)`.
  - `cluster::process` when a cluster session owns the receiver (unchanged, then return).
  - `demodulate(state, dsp_tx, processed_count) -> ControlFlow<()>`; `Break` only when the VFO fails. Calls `taps::acars`, `taps::orbcomm`, `run_vfo(state, processed_count) -> Result<Option<usize>, _>`, the LRPT tap, `radio.process`, then `post_demod::audio_block(state, dsp_tx, audio_count)`.
  - `scanner::sample_tick(state, dsp_tx, block.count)`.
- `iq_block/post_demod.rs`: `audio_block` calls, in today's order, `publish_signal_level`, the APT, SSTV and WEFAX taps, `scanner::deliver_carrier`, `radio::publish_squelch_status`, `transcription::send_block`, `feed_audio_tap`, `record_audio`, `audio::play`.

- [ ] **Step 1: Write the tests** in `tests/command_handlers/block_flow.rs`, one per case: `a_vfo_failure_skips_the_scanner_tick` and `a_demodulated_block_feeds_the_scanner_tick`. A demodulator failure cannot be produced without a fake radio, so that half of the rule is kept by the comment in `process_iq_block` and by review:

```rust
#[test]
fn vfo_failure_skips_the_scanner_tick_and_a_demodulator_failure_does_not() {
    // Arrange a running fake source and an enabled scanner in its settle
    // phase. Case 1: a VFO whose output buffer cannot hold the block (or the
    // existing helper that makes `RxVfo::process` fail): after
    // `process_iq_block` the scanner's settle countdown is unchanged.
    // Case 2: no VFO error: the countdown has advanced by the block length.
}
```

If no existing helper can make the VFO fail without changing production code, pin case 2 only and state that in the test's doc comment.

- [ ] **Step 2:** Run it on the unchanged function. Expected: PASS.
- [ ] **Step 3:** Move the function into stages. Keep every comment with the code it describes.
- [ ] **Step 4:** Gates. Expected: all of `tests/` pass unchanged; every function in the three new files ≤ 44 NLOC.
- [ ] **Step 5:** Remove `#[allow(clippy::too_many_lines)]` from both functions; `controller.rs` no longer contains either. Commit: `Split process_iq_block into stages`.

### Task 6: `cluster.rs` under the file limit

**Files:**
- Create: `controller/cluster/continuity.rs`
- Modify: `controller/cluster.rs`

- [ ] **Step 1:** Move `confirm_stream`, `accept_read` and the helpers and types only they use. Re-export what `cluster.rs` callers use.
- [ ] **Step 2:** Carve `confirm_stream` (46 NLOC) to ≤ 44.
- [ ] **Step 3:** Gates. `cluster.rs` ≤ 500 NLOC. Commit: `Move the cluster read-continuity check to its own file`.

### Task 7: Test files under the file limit

**Files:**
- Modify: `controller/tests/command_handlers.rs` (1139 NLOC), `controller/tests/cluster.rs` (512), `crates/sdr-source-airspy/src/rx/tests.rs` (509)
- Create: files under `controller/tests/command_handlers/`, `controller/tests/cluster/`, `crates/sdr-source-airspy/src/rx/tests/`

- [ ] **Step 1:** Group the tests of `command_handlers.rs` by feature (WEFAX handoff, LRPT, scanner hops, gain, sinks, …) and move each group to `tests/command_handlers/<feature>.rs`. Shared helpers stay in the parent file.
- [ ] **Step 2:** Move one group out of `tests/cluster.rs` and one out of the adapter's `rx/tests.rs` into the directories that already exist next to them.
- [ ] **Step 3:** Gates, including `cargo test -p sdr-source-airspy`. Expected: identical test names and counts (`cargo test -- --list` before and after, compared ignoring module paths); every test file ≤ 500 NLOC.
- [ ] **Step 4:** Commit: `Split the over-limit controller and adapter test files`.

### Task 8: Whole-branch verification and hand-over

- [ ] **Step 1:** `uvx lizard -l rust -T nloc=50 -a 8 --warnings_only crates/sdr-core/src/controller.rs crates/sdr-core/src/controller crates/sdr-source-airspy/src`. Expected: only `DspState::new` (handled in the second pull request).
- [ ] **Step 2:** `cargo test --workspace`; `cargo clippy --all-targets --workspace -- -D warnings`; the same clippy with the installed feature flavour; `cargo fmt --all -- --check`.
- [ ] **Step 3:** `make install` with the maintainer's daily flavour and `--release`. Hand over the smoke checklist. Push only after the maintainer confirms.
