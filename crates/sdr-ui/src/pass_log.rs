//! One log entry per scheduled attempt. The save callback owns the attempt
//! after LOS, so late results and manual retries cannot update a newer pass.

use crate::sidebar::satellites_recorder::{PassOutput, State};
use futures_channel::oneshot;
use gtk4::{gio, glib};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

#[derive(Default)]
pub(crate) struct PassLog {
    active: RefCell<Option<Attempt>>,
    // An acknowledgment can arrive after the attempt moved to its PNG worker.
    audio_requests: RefCell<BTreeMap<PathBuf, oneshot::Sender<()>>>,
    pending: Rc<()>,
}

/// Never cloned. Only the initial save attempt or a cancelled handoff
/// consumes this, even when the first save queues several retries.
pub(crate) struct Attempt {
    log: PathBuf,
    header: String,
    unit: &'static str,
    audio: Option<PathBuf>,
    audio_start: Option<oneshot::Receiver<()>>,
    interrupted: bool,
    pending: Rc<()>,
}

impl PassLog {
    pub(crate) fn in_progress(&self) -> bool {
        // Each attempt holds one extra reference, from arming through the
        // asynchronous PNG export and the append, even if a new pass starts.
        Rc::strong_count(&self.pending) > 1
    }

    /// Called only when the scheduler emits `StartAutoRecord`, before it
    /// waits for a running decoder to release the receiver.
    pub(crate) fn arm(&self, state: &State) {
        let State::BeforePass {
            pass,
            output,
            audio_path,
            ..
        } = state
        else {
            return;
        };
        let (path, protocol, unit) = match output {
            PassOutput::AptPng(path) => (path, "APT", "line"),
            PassOutput::LrptDir(path) => (path, "LRPT", "channel line"),
            PassOutput::SstvDir(path) => (path, "SSTV", "frame"),
        };
        let header = format!(
            "{} {} {:.0}° {protocol}",
            pass.start.strftime("%Y-%m-%d %H:%M:%SZ"),
            pass.satellite,
            pass.max_elevation_deg,
        );
        self.active.replace(Some(Attempt {
            log: path.with_file_name("pass-log.txt"),
            header,
            unit,
            audio: audio_path.clone(),
            audio_start: None,
            interrupted: false,
            pending: Rc::clone(&self.pending),
        }));
    }

    pub(crate) fn audio_requested(&self, path: &Path) {
        if let Some(attempt) = self.active.borrow_mut().as_mut()
            && attempt.audio.as_deref() == Some(path)
        {
            let (tx, rx) = oneshot::channel();
            let mut requests = self.audio_requests.borrow_mut();
            requests.retain(|_, tx| !tx.is_canceled());
            requests.insert(path.to_owned(), tx);
            attempt.audio_start = Some(rx);
        }
    }

    pub(crate) fn audio_started(&self, path: &Path) {
        if let Some(tx) = self.audio_requests.borrow_mut().remove(path) {
            let _ = tx.send(());
        }
    }

    pub(crate) fn interrupt(&self) {
        if let Some(attempt) = self.active.borrow_mut().as_mut() {
            attempt.interrupted = true;
        }
    }

    pub(crate) fn take(&self) -> Option<Attempt> {
        self.active.take()
    }

    pub(crate) fn abort(&self, reason: &str) {
        if let Some(attempt) = self.take() {
            attempt.report(format!("aborted, {reason}"));
        }
    }
}

impl Attempt {
    pub(crate) fn finish(self, received: usize, saved: usize, failed: bool) {
        let phase = if self.interrupted {
            "interrupted"
        } else {
            "armed"
        };
        let images = if failed {
            format!("PNG save failed ({saved} confirmed)")
        } else if saved == 0 {
            "no PNGs saved".to_owned()
        } else if saved == 1 {
            "1 PNG saved".to_owned()
        } else {
            format!("{saved} PNGs saved")
        };
        let unit = self.unit;
        let suffix = if received == 1 { "" } else { "s" };
        self.report(format!(
            "{phase}, {received} {unit}{suffix} decoded, {images}"
        ));
    }

    fn report(self, outcome: String) {
        let Self {
            log,
            header,
            audio,
            audio_start,
            pending,
            ..
        } = self;
        glib::spawn_future_local(async move {
            // Failed starts have no path-specific reply. Bound the wait so a
            // missing acknowledgment can never block quitting indefinitely.
            let audio_started = match audio_start {
                Some(rx) => matches!(
                    glib::future_with_timeout(Duration::from_secs(2), rx).await,
                    Ok(Ok(()))
                ),
                None => false,
            };
            let result = gio::spawn_blocking(move || {
                let audio = audio_summary(audio.as_deref(), audio_started);
                append(&log, &format!("{header} — {outcome}{audio}"))
            })
            .await;
            drop(pending);
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "Could not append satellite pass log"),
                Err(_) => tracing::warn!("Satellite pass log worker panicked"),
            }
        });
    }
}

// The DSP confirms the exact WAV path when its writer opens. A pre-existing
// file at a requested path alone is not proof of a recording.
fn audio_summary(path: Option<&Path>, started: bool) -> String {
    let Some(path) = path else {
        return String::new();
    };
    if !started {
        return ", WAV start unconfirmed".to_owned();
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => format!(", WAV {} bytes", meta.len()),
        _ => ", WAV unavailable".to_owned(),
    }
}

fn append(path: &Path, entry: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("pass log must be a regular file"));
    }
    let mut line = entry.replace(['\n', '\r'], " ");
    line.push('\n');
    file.write_all(line.as_bytes())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests;
