//! LOS save path for a Meteor-M LRPT pass: per-APID PNGs plus
//! optional false-colour composites into the pass directory, off the
//! GTK main loop. Split out of `window/satellites.rs` per the Codacy
//! 500-NLOC file gate on PR #844.

use gtk4::prelude::*;
use sdr_radio::lrpt_image::LrptImage;

use super::super::{Rc, gio, glib};
use super::post_toast;
use super::recorder::RecorderDeps;

/// Log a warning when a Meteor-M pass delivered fewer AVHRR APIDs than
/// the satellite's expected set — the Roscosmos transmission schedule
/// occasionally changes which channels are on (see #645).
fn warn_missing_lrpt_apids(
    snapshots: &[(u16, sdr_lrpt::image::ChannelBuffer)],
    exported_lrpt_pass: Option<(u32, jiff::Timestamp)>,
) {
    // Diagnostic: warn if the satellite delivered some
    // APIDs but not the full per-satellite expected set.
    // Catches schedule changes (e.g. Roscosmos flipping
    // M2-3 between summer-mode c1/c2/c3 and standard
    // c1/c2/c4) as a single log line instead of the user
    // wondering why some composite recipes silently
    // produced nothing. Silent passes are skipped — they're
    // a different failure mode handled by
    // `pass_decoded_nothing` above. Per #645.
    if let Some((norad_id, _aos)) = exported_lrpt_pass
        && let Some(sat) = sdr_sat::KNOWN_SATELLITES
            .iter()
            .find(|s| s.norad_id == norad_id)
    {
        let received_apids: Vec<u16> = snapshots.iter().map(|(apid, _)| *apid).collect();
        let missing = sat.missing_lrpt_apids(&received_apids);
        if !missing.is_empty() {
            tracing::warn!(
                "auto-record LOS: {} delivered APIDs {:?} but expected {:?}; \
             missing {:?} — Roscosmos schedule may have changed (see #645)",
                sat.name,
                received_apids,
                sat.expected_lrpt_apids.unwrap_or(&[]),
                missing,
            );
        }
    }
}

type Composite = (
    crate::lrpt_viewer::CompositeRecipe,
    sdr_lrpt::image::CompositeSnapshot,
);

/// The worker owns its pixels before the next pass can start. On source
/// loss we snapshot the detached pass, on normal LOS the live canvas.
struct LrptPassSnapshot {
    channels: Vec<(u16, sdr_lrpt::image::ChannelBuffer)>,
    composites: Vec<Composite>,
}

impl LrptPassSnapshot {
    fn capture(image: &LrptImage, composites_enabled: bool) -> Self {
        image.with_export_assembler(|assembler| {
            let mut channels: Vec<_> = assembler
                .channels()
                .filter(|(_, channel)| channel.lines > 0)
                .map(|(&apid, channel)| (apid, channel.clone()))
                .collect();
            channels.sort_unstable_by_key(|(apid, _)| *apid);
            let composites = if composites_enabled {
                snapshot_lrpt_composites(assembler)
            } else {
                Vec::new()
            };
            Self {
                channels,
                composites,
            }
        })
    }

    async fn save(self, dir: std::path::PathBuf) -> (String, bool) {
        let dir_for_msg = dir.clone();
        gio::spawn_blocking(move || save_lrpt_files(&dir, self.channels, self.composites))
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("auto-record SaveLrptPass: worker thread panicked: {e:?}");
                (
                    format!(
                        "Pass complete but PNG worker panicked (target was {})",
                        dir_for_msg.display()
                    ),
                    false,
                )
            })
    }
}

/// LOS save for an LRPT pass: one PNG per APID (plus the optional
/// RGB composite) into the pass directory, off the main loop.
/// Split out of [`interpret_recorder_action`] per the 50-NLOC gate
/// (#817).
pub(in crate::window) fn on_save_lrpt_pass(
    deps: &RecorderDeps,
    dir: std::path::PathBuf,
    image: &LrptImage,
) {
    let snapshot = LrptPassSnapshot::capture(image, deps.auto_record_composites_switch.is_active());
    let toast_overlay_weak_for_save = deps.toast_overlay.clone();
    // Clone state for the post-save viewer-close
    // — we need to read `state.lrpt_recording_pass`
    // after the spawn_blocking completes, which
    // requires capturing state into the future.
    let state_lrpt_close = Rc::clone(&deps.state);
    // Snapshot the *current* viewer-window WeakRef BEFORE
    // spawning the worker, mirroring the APT path's
    // pattern from PR #571 round 3. If the user closes
    // the LRPT viewer mid-export and reopens it,
    // `state.lrpt_viewer_window` will point at the new
    // window by the time the callback fires; reading
    // from there could close the wrong window. Cloning
    // the WeakRef pins the identity of the window we'll
    // attempt to close, while staying weak so a
    // closed/dropped window upgrades to None and we
    // no-op. Per CR round 2 on PR #575.
    let exported_lrpt_window_weak = deps.state.lrpt_viewer_window.borrow().as_ref().cloned();
    // Snapshot the recording-pass tuple FIRST so the
    // post-save clear is gated on "this is still the
    // pass we entered with". An overlapping pass-N+1
    // AOS that starts while pass-N is still encoding
    // would otherwise have its slot clobbered when
    // pass-N's completion callback fires `*slot =
    // None`. Same shape as the APT compare-and-clear
    // at `RecorderAction::SavePng`. Per CR round 2 on
    // PR #575.
    let exported_lrpt_pass = *deps.state.lrpt_recording_pass.borrow();
    // Capture "no APIDs decoded" up front. This case has
    // no in-memory imagery to retry — the viewer is empty
    // — so the LOS close gate should fire even though
    // `save_ok` will be false. Without this, the viewer
    // would sit open with a blank canvas across silent
    // Meteor passes (Russian sats are intermittent;
    // many passes produce no LRPT). Per silent-pass
    // diagnosis 2026-05-08.
    let pass_decoded_nothing = snapshot.channels.is_empty();
    if !pass_decoded_nothing {
        warn_missing_lrpt_apids(&snapshot.channels, exported_lrpt_pass);
    }
    glib::spawn_future_local(async move {
        let (result_msg, save_ok) = snapshot.save(dir).await;
        post_toast(&toast_overlay_weak_for_save, &result_msg);
        // Mark the LRPT pass as no-longer-recording for
        // the close-to-tray Quit-confirmation predicate.
        // We clear regardless of save_ok — the pass itself
        // is over (LOS already happened); save_ok only
        // controls whether to close the viewer. Per #512.
        //
        // **Compare-and-clear:** only clear the slot if
        // it still holds the same pass we entered this
        // branch with. If a new AOS overwrote it
        // mid-export (overlapping passes can happen now
        // that composites widen the LOS window), that
        // new pass owns the slot — wiping it would lie
        // to the close-to-tray predicate about the
        // in-flight pass. Mirrors the APT
        // `apt_recording_pass` compare-and-clear from
        // PR #571 round 4. Per CR round 2 on PR #575.
        {
            let mut slot = state_lrpt_close.lrpt_recording_pass.borrow_mut();
            if *slot == exported_lrpt_pass {
                *slot = None;
            }
        }
        // Close the LRPT viewer window now that the
        // PNGs are on disk — resets the viewer for
        // the next pass instead of carrying stale
        // APIDs forward. Per a user request during
        // PR #554 live testing.
        //
        // Only close when at least one channel
        // actually saved (`save_ok`) — on total-
        // failure outcomes (no APIDs decoded, dir
        // create failed, every channel errored, or
        // worker panicked) keep the viewer open so
        // the user can inspect the in-memory image
        // and manually retry the export. Per CR
        // round 9 on PR #554.
        //
        // Runs on the GLib main loop (we re-entered
        // it via `spawn_future_local`), so the weak
        // upgrade + `.close()` is main-thread-safe.
        // Weak-ref upgrade fails closed: if the user
        // already dismissed the window, there's
        // nothing to close. The close-request
        // handler in `open_lrpt_viewer_if_needed`
        // clears the AppState slots so the next AOS
        // opens a fresh viewer.
        //
        // Use the WeakRef we snapshotted at export
        // start (not the current
        // `state.lrpt_viewer_window`) so a viewer
        // reopen during the async save can't trick us
        // into closing the wrong window — same shape
        // as the APT path's snapshot pattern. Per CR
        // round 2 on PR #575.
        // Close-gate logic:
        //
        //   save_ok               → close (PNGs are on disk;
        //                            nothing to keep viewer
        //                            open for)
        //   pass_decoded_nothing  → close (no imagery to
        //                            retry; viewer canvas
        //                            is empty — common on
        //                            silent Russian Meteor
        //                            passes)
        //   !save_ok && !pass_decoded_nothing
        //                         → keep open (real save
        //                            failure with in-memory
        //                            imagery — user can
        //                            inspect + retry export)
        //
        // Both close branches log the reason so the
        // overnight pass log answers "did the viewer
        // reset properly between passes?" with a single
        // grep.
        let should_close = save_ok || pass_decoded_nothing;
        if should_close
            && let Some(window) = exported_lrpt_window_weak
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
        {
            let reason = if save_ok {
                "PNGs saved"
            } else {
                "no APIDs decoded — nothing to retry"
            };
            tracing::info!("auto-record LOS: closing LRPT viewer window ({reason})");
            window.close();
        }
    });
}

fn snapshot_lrpt_composites(assembler: &sdr_lrpt::image::ImageAssembler) -> Vec<Composite> {
    crate::lrpt_viewer::COMPOSITE_CATALOG
        .iter()
        .filter_map(|recipe| {
            assembler
                .clone_channels_for_composite(recipe.r_apid, recipe.g_apid, recipe.b_apid)
                .map(|snap| (*recipe, snap))
        })
        .collect()
}

/// Save one LRPT pass to disk: per-pass directory, one greyscale PNG
/// per decoded APID, and the enabled RGB composites alongside.
/// Returns the toast message plus a "close-worthy" success flag —
/// at least one file saved counts (partial-success outcomes still
/// produced disk artifacts the user can inspect). Runs inside
/// `gio::spawn_blocking`: the ~30 ms per-recipe RGB interleave and
/// all PNG encoding stay off the GTK main thread (CR round 1 on
/// PR #575).
fn save_lrpt_files(
    dir: &std::path::Path,
    snapshots: Vec<(u16, sdr_lrpt::image::ChannelBuffer)>,
    composite_snapshots: Vec<Composite>,
) -> (String, bool) {
    if snapshots.is_empty() {
        tracing::warn!(
            "auto-record SaveLrptPass but no APIDs were decoded — pass produced no imagery",
        );
        return (
            format!(
                "Pass complete, but no LRPT channels decoded — nothing saved to {}",
                dir.display()
            ),
            false,
        );
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        // Per-pass directory created up
        // front so a disk-full / permissions
        // failure surfaces as a single
        // observable error rather than `N`
        // per-channel warnings. Per
        // CodeRabbit round 1 on PR #543.
        tracing::warn!("auto-record SaveLrptPass: failed to create directory {dir:?}: {e}",);
        return (
            format!("Pass complete but couldn't create {}: {e}", dir.display()),
            false,
        );
    }
    let mut saved = 0_usize;
    let mut errors: Vec<String> = Vec::new();
    save_lrpt_channels(dir, snapshots, &mut saved, &mut errors);
    save_lrpt_composites(dir, composite_snapshots, &mut saved, &mut errors);
    let msg = if errors.is_empty() {
        format!(
            "Pass complete — {saved} LRPT file(s) saved to {}",
            dir.display()
        )
    } else {
        format!(
            "Pass complete — {saved} file(s) saved, {} failed: {}",
            errors.len(),
            errors.join("; ")
        )
    };
    // Treat "at least one channel saved" as
    // success for close-purposes — partial-
    // success outcomes still produced disk
    // artifacts the user can inspect.
    (msg, saved > 0)
}

/// Per-APID greyscale saves for an LRPT pass.
fn save_lrpt_channels(
    dir: &std::path::Path,
    snapshots: Vec<(u16, sdr_lrpt::image::ChannelBuffer)>,
    saved: &mut usize,
    errors: &mut Vec<String>,
) {
    for (apid, snap) in snapshots {
        let path = dir.join(format!("apid{apid}.png"));
        match crate::lrpt_viewer::write_greyscale_png(
            &path,
            &snap.pixels,
            sdr_lrpt::image::IMAGE_WIDTH,
            snap.lines,
        ) {
            Ok(()) => {
                tracing::info!(
                    ?path,
                    apid,
                    lines = snap.lines,
                    "auto-record LRPT channel saved",
                );
                *saved += 1;
            }
            Err(e) => {
                tracing::warn!("auto-record LRPT export for APID {apid} to {path:?} failed: {e}",);
                errors.push(format!("APID {apid}: {e}"));
            }
        }
    }
}

/// Composite RGB saves for an LRPT pass. Filename is
/// `composite-{slug}.png` where `slug` is the recipe name with spaces
/// replaced by `-` and path separators by `_` so the disk layout is
/// portable across filesystems. The RGB interleave runs here — inside
/// the `gio::spawn_blocking` worker — so the ~30 ms per-recipe
/// per-pixel walk doesn't block the GTK main thread; the assembler
/// lock was already released after the cheap channel memcpy in the
/// snapshot phase (CR round 1 on PR #575).
fn save_lrpt_composites(
    dir: &std::path::Path,
    composite_snapshots: Vec<Composite>,
    saved: &mut usize,
    errors: &mut Vec<String>,
) {
    // Composite PNGs alongside the per-APID
    // where `slug` is the recipe name with
    // spaces replaced by `-` and path
    // separators replaced by `_` so the disk
    // layout is portable across filesystems.
    //
    // The RGB interleave runs HERE — inside the
    // `gio::spawn_blocking` worker — so the
    // ~30 ms per-recipe per-pixel walk doesn't
    // block the GTK main thread. The assembler
    // lock was released after the cheap channel
    // memcpy in the snapshot phase above. Per
    // CR round 1 on PR #575.
    for (recipe, snap) in composite_snapshots {
        let rgb = sdr_lrpt::image::assemble_rgb_composite(
            &snap.r_pixels,
            &snap.g_pixels,
            &snap.b_pixels,
            snap.height,
        );
        let width = sdr_lrpt::image::IMAGE_WIDTH;
        let height = snap.height;
        let slug = recipe.name.replace(' ', "-").replace(['/', '\\'], "_");
        let path = dir.join(format!("composite-{slug}.png"));
        match crate::lrpt_viewer::write_rgb_png(&path, &rgb, width, height) {
            Ok(()) => {
                tracing::info!(
                    ?path,
                    recipe = recipe.name,
                    width,
                    height,
                    "auto-record LRPT composite saved",
                );
                *saved += 1;
            }
            Err(e) => {
                tracing::warn!(
                    "auto-record LRPT composite {} to {path:?} failed: {e}",
                    recipe.name,
                );
                errors.push(format!("Composite {}: {e}", recipe.name));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_lrpt_export_can_read_pixels_while_stop_is_queued() {
        let live = LrptImage::new();
        live.push_line(64, &[73; sdr_lrpt::image::IMAGE_WIDTH]);
        let queued = live
            .take_for_export()
            .expect("source stop detached the pass");
        live.clear();
        assert!(live.snapshot_channel(64).is_none());
        let snapshot = LrptPassSnapshot::capture(&live, false);
        drop(queued);
        assert_eq!(snapshot.channels[0].1.pixels[0], 73);
        assert_eq!(LrptPassSnapshot::capture(&live, false).channels.len(), 0);
    }

    #[test]
    fn stopped_lrpt_pass_exports_channels_and_composite_after_live_canvas_reuse()
    -> std::io::Result<()> {
        let live = LrptImage::new();
        for (apid, pixel) in [(64, 73), (65, 128), (66, 201)] {
            live.push_line(apid, &[pixel; sdr_lrpt::image::IMAGE_WIDTH]);
        }
        let stopped = live.take_for_export().expect("populated pass");
        live.push_line(68, &[99; sdr_lrpt::image::IMAGE_WIDTH]);
        let snapshot = LrptPassSnapshot::capture(&stopped, true);
        let dir = tempfile::tempdir()?;
        let (message, saved) =
            glib::MainContext::new().block_on(snapshot.save(dir.path().to_owned()));
        assert!(saved, "{message}");
        for name in [
            "apid64.png",
            "apid65.png",
            "apid66.png",
            "composite-Natural-colour-(123).png",
        ] {
            let bytes = std::fs::read(dir.path().join(name))?;
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{name}");
        }
        assert!(!dir.path().join("apid68.png").exists());
        Ok(())
    }
}
