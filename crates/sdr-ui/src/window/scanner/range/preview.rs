use super::Ui;
use crate::messages::{RangePreflightError, RangePreview, RangeReceiver, UiToDsp};
use crate::state::range_search::{Edit, Interrupted, Selection};
use gtk4::gio;
use libadwaita::prelude::*;
use sdr_scanner::range::FrequencyGrid;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

type Snapshot = Result<RangeReceiver, RangePreflightError>;
type Planned = Result<RangePreview, RangePreflightError>;

/// At most one outstanding inspection per form. Editing drops the old
/// reply channels, so neither a late inspection nor a slow plan can enable
/// Start for a different range.
#[derive(Default)]
pub(super) struct Preview {
    rearm: Option<Interrupted>,
    draft: Option<(FrequencyGrid, Instant)>,
    pub(super) selection: Option<Selection>,
    next_check: Option<Instant>,
    inspection: Option<mpsc::Receiver<Snapshot>>,
    receiver: Option<RangeReceiver>,
    planning: Option<mpsc::Receiver<Planned>>,
    plan: Option<Result<RangePreview, String>>,
    reason: Option<String>,
    pub(super) last_label: Option<String>,
}

impl Preview {
    pub(super) fn changed(grid: FrequencyGrid) -> Self {
        Self {
            draft: Some((grid, Instant::now() + Duration::from_millis(180))),
            ..Self::default()
        }
    }

    fn windows_empty(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|s| s.lockouts.len() == s.grid.count() as usize)
    }

    fn accept(&mut self, ui: &Ui, answer: Result<RangeReceiver, String>) {
        self.reason = answer.as_ref().err().cloned();
        let receiver = answer.ok();
        if self.receiver == receiver {
            return;
        }
        self.receiver.clone_from(&receiver);
        self.planning = None;
        self.plan = None;
        let Some(selection) = self.selection.clone() else {
            return;
        };
        ui.show_grid(&selection, None);
        if let Some(receiver) = receiver {
            let (reply, rx) = mpsc::sync_channel(1);
            self.planning = Some(rx);
            // Dense plans build a real detector and FFT. Keep that work
            // off both the GTK event loop and the streaming DSP thread.
            gio::spawn_blocking(move || {
                let result = receiver.plan(selection.grid, &selection.lockouts);
                let _ = reply.try_send(result);
            });
        }
    }

    fn inspect(&mut self, ui: &Ui) {
        if !ui.state.is_running.get() {
            self.inspection = None;
            self.next_check = None;
            self.accept(ui, Err("Press Play on a local Airspy or RTL-SDR".into()));
            return;
        }
        if self.inspection.is_none() && self.next_check.is_none_or(|t| Instant::now() >= t) {
            let (tx, rx) = mpsc::sync_channel(1);
            ui.state.send_dsp(UiToDsp::InspectRange(tx));
            self.inspection = Some(rx);
            self.next_check = Some(Instant::now() + Duration::from_millis(500));
        }
        if let Some(answer) = poll(&mut self.inspection) {
            self.accept(ui, answer);
        }
        if let Some(plan) = poll(&mut self.planning) {
            if let Some(selection) = &self.selection {
                ui.show_grid(
                    selection,
                    plan.as_ref().ok().map(RangePreview::window_count),
                );
            }
            self.plan = Some(plan);
        }
    }

    fn ready(&self, ui: &Ui) -> Result<(), String> {
        if ui.state.satellite_owns_receiver() {
            return Err("A satellite pass has the receiver".into());
        }
        if ui.state.wefax_enabled.get() {
            return Err("Stop WEFAX auto-catch first".into());
        }
        if ui.state.acars_pending.get() || ui.state.acars_enabled.get() {
            return Err("Stop ACARS first".into());
        }
        if ui.state.orbcomm_enabled.get() {
            return Err("Stop Orbcomm first".into());
        }
        if ui.state.scanner_handoff.pending() {
            return Err("Waiting for the previous scan to stop…".into());
        }
        if let Some(reason) = &self.reason {
            return Err(reason.clone());
        }
        let receiver = self.receiver.as_ref().ok_or("Checking receiver…")?;
        if !ui.state.is_running.get() || receiver.geometry.source_id != ui.state.source_id.get().0 {
            return Err("Waiting for the selected receiver…".into());
        }
        if let Some(reason) = &receiver.unavailable {
            return Err(reason.clone());
        }
        match &self.plan {
            None => Err("Planning windows…".into()),
            Some(Err(error)) => Err(error.clone()),
            Some(Ok(plan)) if plan.window_count() == 0 => Err("Unlock a frequency to start".into()),
            Some(Ok(_)) => Ok(()),
        }
    }

    pub(super) fn approved(&mut self, ui: &Ui) -> Result<(Selection, RangePreview), String> {
        self.ready(ui)?;
        let selection = self.selection.take().ok_or("Check the range settings")?;
        let plan = self.plan.take().ok_or("Planning windows…")??;
        Ok((selection, plan))
    }
}

fn poll<T>(
    pending: &mut Option<mpsc::Receiver<Result<T, RangePreflightError>>>,
) -> Option<Result<T, String>> {
    let result = match pending.as_ref()?.try_recv() {
        Ok(value) => value.map_err(|error| error.to_string()),
        Err(mpsc::TryRecvError::Empty) => return None,
        Err(mpsc::TryRecvError::Disconnected) => Err("Receiver preview unavailable".into()),
    };
    *pending = None;
    Some(result)
}

impl Ui {
    pub(super) fn resume_after_pass(&self) {
        if self.state.satellite_owns_receiver() {
            return;
        }
        if let Some(saved) = self.state.range_search.after_pass.take() {
            self.edited();
            if self.grid().ok() == Some(saved.grid) {
                self.preview.borrow_mut().rearm = Some(saved);
            } else {
                self.not_resumed("Search settings changed");
            }
        }
    }

    fn not_resumed(&self, reason: &str) {
        self.active.set_visible(true);
        self.status
            .set_subtitle(&format!("Search did not resume after the pass · {reason}"));
    }

    fn rearm(&self, saved: Interrupted, ready: bool, label: &str) {
        let state = &self.state;
        if !ready {
            self.not_resumed(label);
        } else if saved.session != state.range_search.last_session.get()
            || saved.source != state.source_id.get()
            || self
                .preview
                .borrow()
                .receiver
                .as_ref()
                .is_none_or(|r| r.center_hz != saved.parked_hz)
            || state.stop_pending()
            || state.audio_recording_active.get()
            || state.iq_recording_active.get()
        {
            self.not_resumed("Receiver changed or busy");
        } else if let Some(sw) = self.master.upgrade() {
            sw.set_active(true);
            // Automatic resumption continues the same operator search.
            if let Some(live) = state.range_search.live.borrow_mut().as_mut() {
                live.resumed_from = Some(saved.session);
            }
        }
    }

    pub(super) fn preview_tick(self: &Rc<Self>) {
        let mut view = self.preview.borrow_mut();
        if let Some((grid, due)) = view.draft {
            if Instant::now() < due {
                return;
            }
            view.draft = None;
            let range = &self.state.range_search;
            let mut display = |selection| {
                self.show_grid(&selection, None);
                self.show_exclusions(&selection);
                view.selection = Some(selection);
            };
            let result = if self.original.borrow().is_some() {
                range.preview(grid).map(&mut display)
            } else {
                range.apply(Edit::Select(grid), display)
            };
            if let Err(error) = result {
                self.switch(false, false, &error.to_string());
                self.rows.preview.set_subtitle(&error.to_string());
                return;
            }
        }
        if view.selection.is_none() {
            return;
        }
        let ready = if view.windows_empty() {
            Err("All locked · unlock a frequency to start".into())
        } else {
            view.inspect(self);
            view.ready(self)
        };
        let enabled = ready.is_ok();
        let label = ready.err().unwrap_or_else(|| "Start search · F8".into());
        if view.last_label.as_ref() != Some(&label) {
            self.switch(false, enabled, &label);
            view.last_label = Some(label.clone());
        }
        if (view.plan.is_some() || view.reason.is_some() || view.windows_empty())
            && let Some(saved) = view.rearm.take()
        {
            drop(view);
            self.rearm(saved, enabled, &label);
        }
    }
}
