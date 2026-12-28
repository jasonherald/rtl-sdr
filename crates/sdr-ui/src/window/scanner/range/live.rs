//! The receiver owns the tune and the call. Render the latest accepted
//! snapshot once per GTK poll, even if several transitions arrived together.
use super::super::update_scanner_axis_status_row;
use super::{Ui, direction, mhz, preview::Preview};
use crate::messages::RangeEvent;
use crate::messages::{RangeEventKind as Event, RangeRequest, UiToDsp};
use crate::sidebar::scanner_panel::ACTIVE_CHANNEL_PLACEHOLDER;
use crate::state::range_search::{Edit, Live, Window, history::Station};
use libadwaita::prelude::*;
use sdr_scanner::range::sweep::{Command, Phase, Status, Target};
use std::{rc::Rc, sync::mpsc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Actions {
    target: Target,
    held: bool,
    station: Option<Station>,
}

impl Actions {
    fn for_live(live: &Live) -> Option<Self> {
        let status = live.status.filter(|_| !live.stopping)?;
        let target = status.target?;
        let station = live
            .confirmed
            .and_then(|(id, station)| (status.owner() == Some(id)).then_some(station));
        Some(Self {
            target,
            held: status.held,
            station,
        })
    }
}

impl Ui {
    pub(super) fn start(self: &Rc<Self>) {
        let range = &self.state.range_search;
        if let Some(live) = &*range.live.borrow() {
            self.show_live(live);
            return;
        }
        let ready = self.preview.borrow_mut().approved(self);
        let (selection, plan) = match ready {
            Ok(pair) => pair,
            Err(reason) => {
                self.switch(false, false, &reason);
                self.preview.borrow_mut().last_label = None;
                return;
            }
        };
        let Some(id) = range.last_session.get().checked_add(1) else {
            self.switch(false, false, "Restart the app to search again");
            return;
        };
        if self.original.borrow().is_some() {
            if let Err(error) = range.apply(Edit::Select(selection.grid), |_| {}) {
                self.switch(false, false, &error.to_string());
                return;
            }
            self.original.take();
            self.drafting(false);
        }
        range.last_session.set(id);
        let source = self.state.source_id.get();
        let grid = selection.grid;
        let (request, events) =
            RangeRequest::new(source, id, plan.center_hz(), grid, selection.lockouts);
        let parked_hz = request.center_hz;
        let start = UiToDsp::StartRangeSearch(Box::new(request.with_preview(plan)));
        if self.state.ui_tx.send(start).is_err() {
            self.finish("Receiver disconnected");
            return;
        }
        let live = Live {
            resumed_from: None,
            parked_hz,
            id,
            source,
            grid,
            events,
            window: None,
            status: None,
            confirmed: None,
            stopping: false,
        };
        self.preview.replace(Preview::default());
        self.show_live(&live);
        range.live.replace(Some(live));
    }

    pub(super) fn stop(self: &Rc<Self>) {
        let mut slot = self.state.range_search.live.borrow_mut();
        let Some(live) = slot.as_mut().filter(|s| !s.stopping) else {
            return;
        };
        live.stopping = true;
        // Keep draining through the terminal event, including any lockout
        // already accepted before Stop reached the receiver.
        self.state
            .send_dsp(UiToDsp::RangeSearch(Command::Stop { session: live.id }));
        self.show_live(live);
    }

    pub(super) fn receive(self: &Rc<Self>) {
        let range = &self.state.range_search;
        let Some(mut live) = range.live.take() else {
            return;
        };
        let mut changed = false;
        for _ in 0..crate::messages::RangeEvents::MAX_BATCH {
            let event = match live.events.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.measurements(&live, Some(true));
                    self.finish("Range Search disconnected");
                    return;
                }
            };
            if event.source_id != live.source
                || event.visit.session != live.id
                || live
                    .window
                    .is_some_and(|w| event.visit.serial < w.visit.serial)
            {
                continue;
            }
            range
                .history
                .borrow_mut()
                .observe(event.visit, &event.kind, live.resumed_from);
            let lost = matches!(&event.kind, Event::Failed(_));
            if let Some(reason) = self.apply_event(&mut live, event) {
                self.measurements(&live, Some(lost));
                self.finish(&reason);
                return;
            }
            changed = true;
        }
        changed |= self.measurements(&live, None);
        if live.source != self.state.source_id.get() && !live.stopping {
            range.live.replace(Some(live));
            self.stop();
            return;
        }
        if changed {
            self.show_live(&live);
        }
        range.live.replace(Some(live));
    }

    fn measurements(&self, live: &Live, terminal: Option<bool>) -> bool {
        let mut changed = false;
        let mut history = self.state.range_search.history.borrow_mut();
        if let Some(progress) = live.events.take_progress() {
            let before = history.tone_for(progress.target);
            history.progress(progress);
            changed = before != history.tone_for(progress.target);
        }
        if let Some(lost) = terminal {
            history.finish(live.id, lost);
        }
        changed
    }

    fn apply_event(&self, live: &mut Live, event: RangeEvent) -> Option<String> {
        let visit = event.visit;
        match event.kind {
            Event::Window {
                center_hz,
                total,
                first_hz,
                last_hz,
                ..
            } => {
                self.set_window(
                    live,
                    Window {
                        visit,
                        total,
                        center_hz,
                        first_hz,
                        last_hz,
                    },
                );
            }
            Event::Status(status) => {
                if live.window.is_some_and(|w| w.visit == visit)
                    && status.visit == visit
                    && status.target.is_none_or(|t| t.visit == visit)
                {
                    live.status = Some(status);
                }
            }
            Event::LockedOut(hz) => return self.lockout(live, hz),
            Event::Stopped => return Some("Stopped".into()),
            Event::Empty => return Some("Stopped · all frequencies locked".into()),
            Event::Failed(reason) | Event::Rejected(reason) => {
                return Some(format!("Search failed · {reason}"));
            }
            Event::HitStarted(hit)
                if live.window.is_some_and(|w| w.visit == visit) && hit.target.visit == visit =>
            {
                live.confirmed = Some((hit.target, Station::from(&hit)));
            }
            Event::HitStarted(_) => {}
            Event::HitEnded { target, .. } => {
                if live.confirmed.is_some_and(|(id, _)| id == target) {
                    live.confirmed = None;
                }
            }
        }
        None
    }

    fn set_window(&self, live: &mut Live, window: Window) {
        if live.window.is_none_or(|w| w.total != window.total)
            && let Some(selection) = self.state.range_search.selection()
        {
            self.show_grid(&selection, Some(window.total));
        }
        live.window = Some(window);
        live.status = None;
        live.confirmed = None;
    }

    fn lockout(&self, live: &Live, hz: u64) -> Option<String> {
        let result = self
            .state
            .range_search
            .apply(Edit::Lockout(live.grid, hz), |s| {
                self.show_grid(&s, live.window.map(|w| w.total));
                self.show_exclusions(&s);
            });
        if let Err(error) = result {
            self.state
                .send_dsp(UiToDsp::RangeSearch(Command::Stop { session: live.id }));
            return Some(format!("Cannot save lockout. {error}"));
        }
        None
    }

    fn finish(self: &Rc<Self>, message: &str) {
        self.controls(true);
        self.switch(false, false, "Checking receiver…");
        self.spectrum.exit_scanner_mode();
        self.axis_session.set(None);
        update_scanner_axis_status_row(&self.axis, None);
        self.window.set_visible(false);
        self.channel.set_subtitle(ACTIVE_CHANNEL_PLACEHOLDER);
        self.status.set_subtitle(message);
        self.active.set_visible(true);
        self.actions(None);
        self.edited();
    }

    pub(super) fn show_live(self: &Rc<Self>, live: &Live) {
        self.controls(false);
        self.active.set_visible(true);
        let label = if live.stopping {
            "Stopping…"
        } else {
            "Stop search · F8"
        };
        self.switch(!live.stopping, !live.stopping, label);
        self.status.set_subtitle(if live.stopping {
            label
        } else {
            phase(live.status)
        });
        self.window.set_visible(live.window.is_some());
        if let Some(w) = live.window {
            self.window.set_subtitle(&format!(
                "{} · {} of {}\n{} to {} MHz\nCenter {} MHz",
                direction(live.grid),
                w.visit.window + 1,
                w.total,
                mhz(w.first_hz),
                mhz(w.last_hz),
                mhz(w.center_hz)
            ));
        }
        let target = live.status.and_then(|s| s.target.map(|t| (t, s.held)));
        self.channel.set_subtitle(&target.map_or_else(
            || ACTIVE_CHANNEL_PLACEHOLDER.into(),
            |(t, _)| {
                let mut label = format!("{} MHz", mhz(t.frequency_hz));
                let reading = self.state.range_search.history.borrow().tone_for(t);
                if reading != sdr_dsp::tone_detect::CtcssReading::Unknown {
                    label.push_str(" · ");
                    label.push_str(&super::history::tone_label(reading));
                }
                label
            },
        ));
        self.show_axis(live);
        self.actions(Actions::for_live(live));
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "validated RF limits fit exactly in the spectrum's f64 coordinates"
    )]
    fn show_axis(&self, live: &Live) {
        let width = f64::from(live.grid.settings().bandwidth_hz);
        if self.axis_session.replace(Some(live.id)) != Some(live.id) {
            let mut centers = live.grid.centers();
            let first = centers.next().unwrap_or_default();
            let last = centers.next_back().unwrap_or(first);
            let min = first.min(last) as f64 - width / 2.0;
            let max = first.max(last) as f64 + width / 2.0;
            self.spectrum.enter_scanner_mode(min, max);
            update_scanner_axis_status_row(&self.axis, Some((min, max)));
        }
        self.spectrum
            .set_cluster_center(live.window.map(|w| w.center_hz));
        if let Some(target) = live.status.and_then(Status::owner) {
            self.spectrum
                .set_scanner_active_channel(target.frequency_hz as f64, width);
        } else {
            self.spectrum.clear_scanner_active_channel();
        }
    }

    fn actions(self: &Rc<Self>, for_call: Option<Actions>) {
        if self.actions_for.replace(for_call) == for_call {
            return;
        }
        let row = &self.rows.actions;
        while let Some(child) = row.first_child() {
            row.remove(&child);
        }
        row.set_visible(for_call.is_some());
        let Some(action) = for_call else {
            return;
        };
        let target = action.target;
        let toggle = if action.held {
            ("Resume", Command::Resume(target))
        } else {
            ("Hold", Command::Hold(target))
        };
        for (label, command) in [
            toggle,
            ("Skip", Command::Skip(target)),
            ("Lock out", Command::Lockout(target)),
        ] {
            let button = gtk4::Button::with_label(label);
            button.set_hexpand(true);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(ui) = weak
                    .upgrade()
                    .filter(|u| u.selected() && u.actions_for.get() == for_call)
                {
                    ui.state.send_dsp(UiToDsp::RangeSearch(command));
                }
            });
            row.append(&button);
        }
        if let Some(station) = action.station {
            let button = gtk4::Button::with_label("Bookmark");
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade().filter(|u| u.actions_for.get() == for_call) {
                    let reading = ui.state.range_search.history.borrow().tone_for(target);
                    ui.bookmark(station, reading);
                }
            });
            row.append(&button);
        }
    }
}

fn phase(status: Option<Status>) -> &'static str {
    let Some(s) = status else { return "Tuning…" };
    match s.phase {
        Phase::Tuning => "Tuning…",
        Phase::Searching => "Searching",
        Phase::Verifying => "Verifying",
        Phase::Listening if s.held => "Held · listening",
        Phase::Listening => "Listening",
        Phase::Waiting if s.held => "Held · waiting for reply",
        Phase::Waiting => "Waiting for reply",
        Phase::HeldQuiet => "Held · quiet",
        Phase::NeedsPlan => "Updating windows…",
        Phase::Stopped | Phase::Empty => "Stopped",
    }
}
