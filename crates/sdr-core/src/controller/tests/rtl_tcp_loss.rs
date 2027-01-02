//! The `rtl_tcp` client's own loss (#1062), from a real client on a
//! loopback server, through real controller commands, to the status and
//! the WAV. No test claims a receiver.
use super::wefax_reconnect::{accept_receiver, wait_until};
use super::*;
use crate::messages::{IqLoss, IqRecordingSummary};
use sdr_source_network::rtl_tcp::RX_BUFFER_SOFT_CAP_BYTES;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::time::Instant;

/// Any I/Q byte. These tests count pairs and do not read them.
const BYTE: u8 = 0x80;
const BYTES_PER_PAIR: usize = 2;

/// Pairs that the client has to discard, in one overflow and in a later one.
const FIRST: u64 = 50;
const SECOND: u64 = 30;

/// An engine whose `rtl_tcp` client is connected to a server on the loopback.
struct Link {
    state: DspState,
    tx: mpsc::Sender<DspToUi>,
    rx: mpsc::Receiver<DspToUi>,
    listener: TcpListener,
    peer: TcpStream,
    fft: SharedFftBuffer,
    /// Bytes sent to the connected client that no block has read yet.
    unread: usize,
}

impl Link {
    fn open() -> Self {
        let (tx, rx) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        state.network.host = "127.0.0.1".into();
        state.network.port = listener.local_addr().unwrap().port();
        state.source_type = SourceType::RtlTcp;
        source::open_source(&mut state, &tx).unwrap();
        state.running = true;
        let peer = accept_receiver(&listener, &state);
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        Self {
            state,
            tx,
            rx,
            listener,
            peer,
            fft,
            unread: 0,
        }
    }

    /// Accepts the client that a rebuild or a new Play has just started.
    fn accept(&mut self) {
        self.peer = accept_receiver(&self.listener, &self.state);
        self.unread = 0;
    }

    fn send(&mut self, command: UiToDsp) {
        handle_command(&mut self.state, &self.tx, command);
    }

    /// Stop, then Play: a new client and a new session.
    fn play_again(&mut self) {
        stop_source(&mut self.state, &self.tx, Ended::StopCommand);
        source::open_source(&mut self.state, &self.tx).unwrap();
        self.state.running = true;
        self.accept();
    }

    /// What the connected client itself has counted.
    fn counted(&self) -> u64 {
        let source = self.state.source.as_ref().expect("a client");
        source.iq_loss().expect("it counts its loss").live.bridge
    }

    /// Sends one pair, for the next block to read.
    fn pair(&mut self) {
        self.peer.write_all(&[BYTE; BYTES_PER_PAIR]).unwrap();
        self.unread += BYTES_PER_PAIR;
    }

    /// Fills the client's buffer and sends `pairs` more, which it has to
    /// discard. Returns when the client has counted them.
    fn overflow(&mut self, pairs: u64) {
        let expected = self.counted() + pairs;
        let room = RX_BUFFER_SOFT_CAP_BYTES - self.unread;
        let excess = usize::try_from(pairs).unwrap() * BYTES_PER_PAIR;
        self.peer.write_all(&vec![BYTE; room + excess]).unwrap();
        wait_until(|| (self.counted() == expected).then_some(()));
        self.unread = RX_BUFFER_SOFT_CAP_BYTES;
    }

    /// Reads one block of samples, which an open WAV receives.
    fn block(&mut self) {
        // The engine counts the pairs it reads and zeroes the count when
        // it logs its rates, every two seconds. Each attempt starts that
        // interval again, so the count is this block's on any machine.
        self.state.diag.iq_samples_read = 0;
        wait_until(|| {
            self.state.diag.log_at = Instant::now();
            process_iq_block(&mut self.state, &self.tx, &self.fft);
            (self.state.diag.iq_samples_read > 0).then_some(())
        });
        let pairs = usize::try_from(self.state.diag.iq_samples_read).unwrap();
        self.unread -= pairs * BYTES_PER_PAIR;
    }

    /// Opens a WAV, which then receives every block.
    fn record(&mut self, name: &str) -> recording_acars::TempWav {
        let wav = recording_acars::temp_wav(name);
        self.send(UiToDsp::StartIqRecording(wav.path()));
        wav
    }

    /// Closes the WAV and returns what the engine has reported since the
    /// last call: the session's totals, oldest first, and the WAV's summary.
    fn finish(&mut self) -> (Vec<IqLoss>, Vec<IqRecordingSummary>) {
        self.send(UiToDsp::StopIqRecording);
        let events = drain(&self.rx);
        let totals = events.iter().filter_map(|event| match event {
            DspToUi::IqLossChanged { lost, .. } => Some(*lost),
            _ => None,
        });
        let summaries = events.iter().filter_map(|event| match event {
            DspToUi::IqRecordingStopped(summary) => Some(summary.clone()),
            _ => None,
        });
        (totals.collect(), summaries.collect())
    }
}

/// The app's own loss of `pairs`, as a full buffer causes it.
fn discarded(pairs: u64) -> IqLoss {
    IqLoss {
        driver: 0,
        bridge: pairs,
    }
}

fn gaps(pairs: u64) -> IqRecordingSummary {
    IqRecordingSummary {
        lost: discarded(pairs),
        possible_gaps: 0,
        write_error: None,
    }
}

#[test]
fn rtl_tcp_recording_with_overflow_warns() {
    let mut link = Link::open();
    let _wav = link.record("rtl-tcp-overflow");
    link.pair();
    link.block();
    link.overflow(FIRST);
    link.block();
    let (totals, summaries) = link.finish();
    let warning = gaps(FIRST).warning().expect("a warning");
    assert!(warning.contains("driver 0, queue 50"), "{warning}");
    assert_eq!(summaries, [gaps(FIRST)]);
    assert_eq!(totals.last(), Some(&discarded(FIRST)));
}

/// The gap is still ahead of the reader when the WAV opens, so the WAV's
/// first block is the first after it.
#[test]
fn rtl_tcp_loss_before_recording_is_not_charged_to_it() {
    let mut link = Link::open();
    link.overflow(FIRST);
    let _wav = link.record("rtl-tcp-earlier-loss");
    link.block();
    link.block();
    let (totals, summaries) = link.finish();
    assert_eq!(summaries, [gaps(0)]);
    assert!(gaps(0).warning().is_none());
    assert_eq!(totals.last(), Some(&discarded(FIRST)));
}

/// Retry builds a new client, whose count starts at zero. The WAV and the
/// status go on, and keep what the first client lost.
#[test]
fn rtl_tcp_loss_after_retry_is_reported() {
    let mut link = Link::open();
    let _wav = link.record("rtl-tcp-retry");
    link.pair();
    link.block();
    link.overflow(FIRST);
    link.block();
    link.send(UiToDsp::RetryRtlTcpNow);
    link.accept();
    assert_eq!(link.counted(), 0, "a new client");
    link.pair();
    link.block();
    link.overflow(SECOND);
    link.block();
    let (totals, summaries) = link.finish();
    assert_eq!(summaries, [gaps(FIRST + SECOND)]);
    assert_eq!(totals.last(), Some(&discarded(FIRST + SECOND)));
}

/// The first client goes with its buffer, so what it discarded and nobody
/// read yet is a gap before the next block that the WAV receives.
#[test]
fn rtl_tcp_loss_unread_at_a_retry_is_a_gap_in_a_wav_that_goes_on() {
    let mut link = Link::open();
    let _wav = link.record("rtl-tcp-unread-loss");
    link.pair();
    link.block();
    link.overflow(FIRST);
    link.send(UiToDsp::RetryRtlTcpNow);
    link.accept();
    link.pair();
    link.block();
    let (totals, summaries) = link.finish();
    assert_eq!(summaries, [gaps(FIRST)]);
    assert_eq!(totals.last(), Some(&discarded(FIRST)));
}

/// No block follows the gap, so the WAV has none. The session has the loss.
#[test]
fn rtl_tcp_loss_unread_at_a_retry_is_no_gap_in_a_wav_that_ends_there() {
    let mut link = Link::open();
    let _wav = link.record("rtl-tcp-ends-at-retry");
    link.pair();
    link.block();
    link.overflow(FIRST);
    link.send(UiToDsp::RetryRtlTcpNow);
    link.accept();
    let (totals, summaries) = link.finish();
    assert_eq!(summaries, [gaps(0)]);
    assert_eq!(totals.last(), Some(&discarded(FIRST)));
}

/// What a Retry carried over belongs to the session that Stop ended.
#[test]
fn rtl_tcp_play_starts_the_loss_count_from_zero() {
    let mut link = Link::open();
    link.overflow(FIRST);
    link.send(UiToDsp::RetryRtlTcpNow);
    link.accept();
    link.play_again();
    let (totals, _) = link.finish();
    // Each Play opens the status at zero. The Retry reports what its
    // client lost, exactly.
    assert_eq!(totals, [discarded(0), discarded(FIRST), discarded(0)]);

    let _wav = link.record("rtl-tcp-next-play");
    link.pair();
    link.block();
    link.overflow(SECOND);
    link.block();
    let (totals, summaries) = link.finish();
    assert_eq!(summaries, [gaps(SECOND)]);
    assert_eq!(totals, [discarded(SECOND)]);
}
