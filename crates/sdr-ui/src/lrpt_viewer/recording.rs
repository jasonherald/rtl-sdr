//! Scheduled passes are detached by the DSP before the following reset.
//! GTK keeps only pass metadata and bounded handles to unfinished jobs.

mod files;

use crate::state::AppState;
use crate::viewer::plain_toast;
use files::Job;
use gtk4::{gio, glib, prelude::*};
use libadwaita as adw;
use sdr_core::messages::{DspToUi, UiToDsp};
use sdr_radio::lrpt_image::LrptImage;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;

const MAX_FAILED_PASSES: usize = 2;

type Overlay = glib::WeakRef<adw::ToastOverlay>;

#[derive(Default)]
pub(crate) struct LrptSaves {
    waiting: RefCell<VecDeque<Pending>>,
    events_drained: Cell<bool>,
    running: Cell<usize>,
    failed: RefCell<VecDeque<(Job, Overlay)>>,
}

struct Pending {
    attempt: Option<crate::pass_log::Attempt>,
    generation: u64,
    pass: (u32, jiff::Timestamp),
    dir: PathBuf,
    composites: bool,
    window: Option<glib::WeakRef<adw::Window>>,
    overlay: Overlay,
    stopped: Option<LrptImage>,
}

impl LrptSaves {
    pub(crate) fn in_progress(&self) -> bool {
        self.running.get() != 0 || !self.waiting.borrow().is_empty() || self.has_failed()
    }

    pub(crate) fn awaiting_finalization(&self) -> bool {
        !self.waiting.borrow().is_empty()
    }

    pub(crate) fn has_failed(&self) -> bool {
        !self.failed.borrow().is_empty()
    }

    /// Stop and LOS may cross in the two message queues. If stop won,
    /// its event owns the image and the pending DSP reply will be empty.
    fn remember_stop(&self, image: Option<&LrptImage>) {
        if let Some(image) = image
            && let Some(first) = self.waiting.borrow_mut().front_mut()
        {
            first.stopped.get_or_insert_with(|| image.clone());
        }
    }

    fn refresh(&self, banner: &adw::Banner) {
        let label = self.failed.borrow().front().map(|(job, _)| {
            let name = job.dir.file_name().unwrap_or_default().to_string_lossy();
            format!("{} unsaved LRPT file(s) — {name}", job.count())
        });
        banner.set_revealed(label.is_some());
        if let Some(title) = label {
            banner.set_title(&title);
        }
    }

    fn retry_later(&self, job: Job, overlay: &Overlay, reason: &str) -> String {
        let mut message = format!(
            "{} LRPT file(s) failed in {}. {reason}. Use Retry PNG in the LRPT viewer.",
            job.count(),
            job.dir.display()
        );
        let mut failed = self.failed.borrow_mut();
        if failed.len() >= MAX_FAILED_PASSES
            && let Some((old, _)) = failed.pop_front()
        {
            tracing::warn!(?old.dir, "LRPT retry queue full, retiring oldest pass");
            message = format!(
                "Discarded oldest unsaved pass {}. {message}",
                old.dir.display()
            );
        }
        failed.push_back((job, overlay.clone()));
        message
    }
}

pub(crate) fn finish(
    state: &Rc<AppState>,
    dir: PathBuf,
    composites: bool,
    overlay: &Overlay,
    stopped: Option<LrptImage>,
) {
    let Some(pass) = *state.lrpt_recording_pass.borrow() else {
        state.pass_log.abort("no LRPT recording");
        tracing::warn!("LRPT save requested without a scheduled pass");
        return;
    };
    let pending = Pending {
        attempt: state.pass_log.take(),
        generation: state.lrpt_image.with_pass(|generation, _| generation),
        pass,
        dir,
        composites,
        window: state.lrpt_viewer_window.borrow().clone(),
        overlay: overlay.clone(),
        stopped: None,
    };
    if stopped.is_some() {
        start(state, pending, stopped);
    } else {
        state.lrpt_saves.waiting.borrow_mut().push_back(pending);
        if state.lrpt_saves.events_drained.get() {
            disconnected(state);
        } else if state.ui_tx.send(UiToDsp::FinalizeLrptPass).is_err() {
            // The opposite queue may still contain a detached stop or
            // finalization payload. Only the event drain can rule that out.
            tracing::warn!("LRPT command disconnected, awaiting buffered events");
        }
    }
}

/// The stop event can carry the pass before its finalization reply arrives.
/// Forward it to the satellite scheduler even when a pending save needs it.
pub(crate) fn handle_pass_event(
    state: &Rc<AppState>,
    event: DspToUi,
    on_stop: impl FnOnce(Option<LrptImage>),
) {
    match event {
        DspToUi::SourceStopped(image) => {
            state.lrpt_saves.remember_stop(image.as_ref());
            on_stop(image);
        }
        DspToUi::LrptPassFinalized(image) => finalized(state, image),
        _ => tracing::warn!("unexpected DSP event while handling an LRPT pass"),
    }
}

/// No further replies can arrive. A stopped pass has its own pixels.
/// The UI may already be on the next pass while the DSP has yet to
/// process its reset. Only the first request for this canvas can take it.
pub(crate) fn disconnected(state: &Rc<AppState>) {
    state.lrpt_saves.events_drained.set(true);
    let waiting = state.lrpt_saves.waiting.take();
    for mut pending in waiting {
        let image = pending.stopped.take().or_else(|| {
            if pending.generation == state.lrpt_image.with_pass(|generation, _| generation) {
                state.lrpt_image.take_for_export()
            } else {
                None
            }
        });
        start(state, pending, image);
    }
}

fn finalized(state: &Rc<AppState>, image: Option<LrptImage>) {
    let Some(mut pending) = state.lrpt_saves.waiting.borrow_mut().pop_front() else {
        tracing::warn!("Unexpected LRPT finalization reply");
        return;
    };
    let image = image.or_else(|| pending.stopped.take());
    start(state, pending, image);
}

fn start(state: &Rc<AppState>, mut pending: Pending, image: Option<LrptImage>) {
    if state
        .lrpt_recording_pass
        .borrow()
        .is_some_and(|current| current != pending.pass)
        && let Some(view) = state.lrpt_viewer.borrow().as_ref()
    {
        view.reset_after_handoff();
    }
    let Some(image) = image else {
        if let Some(attempt) = pending.attempt.take() {
            attempt.finish(0, 0, false);
        }
        if let Some(overlay) = pending.overlay.upgrade() {
            overlay.add_toast(plain_toast("Pass complete, but no LRPT channels decoded"));
        }
        retire(state, pending, true);
        return;
    };
    let job = Job::new(
        pending.dir.clone(),
        image,
        pending.composites,
        pending.pass.0,
    );
    write(state, job, pending.overlay.clone(), Some(pending));
}

fn retire(state: &AppState, pending: Pending, close: bool) {
    // Pass identity and window identity are independent. The next pass
    // may reuse the window, or the user may have reopened it during I/O.
    let current = state
        .lrpt_recording_pass
        .borrow_mut()
        .take_if(|p| *p == pending.pass)
        .is_some();
    if current
        && close
        && let Some(window) = pending.window.and_then(|w| w.upgrade())
    {
        let current_window = state
            .lrpt_viewer_window
            .borrow()
            .as_ref()
            .and_then(glib::WeakRef::upgrade);
        if current_window.as_ref() == Some(&window) {
            window.close();
        }
    }
}

fn write(state: &Rc<AppState>, job: Job, overlay: Overlay, pending: Option<Pending>) {
    let state = Rc::clone(state);
    state
        .lrpt_saves
        .running
        .set(state.lrpt_saves.running.get() + 1);
    glib::spawn_future_local(async move {
        // The clone shares only the frozen image, and keeps it recoverable
        // if the worker panics.
        let mut worker = job.clone();
        let (job, result) = gio::spawn_blocking(move || {
            let result = worker.write();
            (worker, result)
        })
        .await
        .unwrap_or_else(|_| (job, Err("PNG worker panicked".to_owned())));
        let saves = &state.lrpt_saves;
        let success = result.is_ok();
        let mut pending = pending;
        if let Some(attempt) = pending.as_mut().and_then(|pass| pass.attempt.take()) {
            let (lines, confirmed) = job.outcome_counts();
            attempt.finish(lines, confirmed, !success);
        }
        let message = match result {
            Ok(()) => format!("LRPT images saved to {}", job.dir.display()),
            Err(reason) => saves.retry_later(job, &overlay, &reason),
        };
        saves.running.set(saves.running.get() - 1);
        if let Some(view) = state.lrpt_viewer.borrow().as_ref() {
            saves.refresh(&view.retry);
        }
        if let Some(pending) = pending {
            retire(&state, pending, success);
        }
        if let Some(overlay) = overlay.upgrade() {
            overlay.add_toast(plain_toast(&message));
        }
    });
}

pub(super) fn connect_retry(state: &Rc<AppState>, banner: &adw::Banner) {
    state.lrpt_saves.refresh(banner);
    let weak = Rc::downgrade(state);
    banner.connect_button_clicked(move |banner| {
        let Some(state) = weak.upgrade() else { return };
        let Some((job, overlay)) = state.lrpt_saves.failed.borrow_mut().pop_front() else {
            return;
        };
        state.lrpt_saves.refresh(banner);
        write(&state, job, overlay, None);
    });
}

#[cfg(test)]
mod tests;
