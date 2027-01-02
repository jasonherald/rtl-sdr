//! The log lines of the client's connection. The engine's `source opened`
//! is before the first of them: the client connects, and connects again, on
//! a thread of its own.
//!
//! - `rtl_tcp connected` (debug): the server has answered. `attempt` counts
//!   the failed ones before it, `connect_ms` is how long this one took, and
//!   `outage_ms` is the time since the last connection was lost.
//! - `rtl_tcp connection ended` (debug): `reason` is `stopped` if this app
//!   closed it, and `lost` if not. For a lost one, a line of the reader
//!   before it says how: closed by the server, stalled, or an error. One
//!   that ends on corrupt data has the older warning `data pump terminated`
//!   and not this line, as there is no reconnect.
//! - `rtl_tcp connect failed` (warning).
//!
//! `retry_in_ms` is the wait before the next attempt. It is absent if there
//! is none: the app has stopped the client, or the server's answer needs the
//! user. No line has the key of a server, and the host has nothing that
//! stood before an `@`.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use sdr_types::{SourceError, diag};

use super::manager::backoff_delay;
use super::{ConnectionState, SharedState};

/// The connection that is tried, in use, or was lost last.
pub(super) struct Link<'a> {
    shared: &'a SharedState,
    host: &'a str,
    port: u16,
    asked: Instant,
    connected: Instant,
    lost: Option<Instant>,
}

impl<'a> Link<'a> {
    pub(super) fn new(shared: &'a SharedState, host: &'a str, port: u16) -> Self {
        let now = Instant::now();
        Self {
            shared,
            host: diag::address_host(host),
            port,
            asked: now,
            connected: now,
            lost: None,
        }
    }

    /// Call before each attempt.
    pub(super) fn asking(&mut self) {
        self.asked = Instant::now();
    }

    /// Call once the server has answered.
    pub(super) fn connected(&mut self, attempt: u32) {
        self.connected = Instant::now();
        let lost = self.lost.take();
        if !tracing::enabled!(target: diag::SOURCE, tracing::Level::DEBUG) {
            return;
        }
        let state = self.shared.state.lock().map(|state| state.clone());
        let Ok(ConnectionState::Connected {
            tuner,
            codec,
            granted_role,
        }) = state
        else {
            return;
        };
        tracing::debug!(
            target: diag::SOURCE,
            host = %self.host,
            port = self.port,
            attempt,
            connect_ms = millis(self.connected - self.asked),
            outage_ms = lost.map(|lost| millis(self.connected - lost)),
            tuner = ?tuner.tuner,
            gain_count = tuner.gain_count,
            ?codec,
            role = granted_role.map(tracing::field::debug),
            "rtl_tcp connected"
        );
    }

    /// Call when a connection has ended that can be made again.
    pub(super) fn ended(&mut self) {
        let now = Instant::now();
        self.lost = Some(now);
        let stopped = self.shared.shutdown.load(Ordering::Relaxed);
        tracing::debug!(
            target: diag::SOURCE,
            reason = if stopped { "stopped" } else { "lost" },
            connected_ms = millis(now - self.connected),
            // A connection that stood starts the schedule again.
            retry_in_ms = self.retry_in_ms(0),
            "rtl_tcp connection ended"
        );
    }

    /// Call when an attempt has failed. `terminal`: there is no other.
    pub(super) fn failed(&self, error: &SourceError, attempt: u32, terminal: bool) {
        let retry_in_ms = self.retry_in_ms(attempt).filter(|_| !terminal);
        tracing::warn!(
            e = %error,
            host = %self.host,
            port = self.port,
            attempt,
            connect_ms = millis(self.asked.elapsed()),
            retry_in_ms,
            "rtl_tcp connect failed"
        );
    }

    fn retry_in_ms(&self, attempt: u32) -> Option<u64> {
        let stopped = self.shared.shutdown.load(Ordering::Relaxed);
        (!stopped).then(|| millis(backoff_delay(attempt)))
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}
