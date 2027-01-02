use super::*;
use sdr_server_rtltcp::codec::Codec;
use sdr_server_rtltcp::extension::{CLIENT_HELLO_LEN, ClientHello, Role, ServerExtension, Status};
use sdr_server_rtltcp::protocol::{COMMAND_LEN, Command, CommandOp, DongleInfo, TunerTypeCode};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);
const ORIGINAL: u32 = 14_230_000;
const PASS: u32 = 137_900_000;

pub(super) fn wait_until<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for rtl_tcp");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn accept_receiver(listener: &TcpListener, state: &DspState) -> TcpStream {
    let (mut peer, _) = wait_until(|| listener.accept().ok());
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(TIMEOUT)).unwrap();
    let extension = if state.rtl_tcp.requested_role == Role::Listen {
        let mut buf = [0; CLIENT_HELLO_LEN];
        peer.read_exact(&mut buf).unwrap();
        let hello = ClientHello::from_bytes(&buf).expect("listener hello");
        assert_eq!(hello.role, Role::Listen);
        Some(ServerExtension {
            version: hello.version,
            granted_role: Some(Role::Listen),
            codec: Codec::None,
            status: Status::Ok,
        })
    } else {
        None
    };
    let info = DongleInfo {
        tuner: TunerTypeCode::R820t,
        gain_count: 29,
    };
    peer.write_all(&info.to_bytes()).unwrap();
    if let Some(extension) = extension {
        peer.write_all(&extension.to_bytes()).unwrap();
    }
    wait_until(
        || match state.source.as_ref()?.rtl_tcp_connection_state()? {
            RtlTcpConnectionState::Connected { .. } => Some(()),
            _ => None,
        },
    );
    peer
}

fn read_command(peer: &mut TcpStream) -> Command {
    let mut buf = [0; COMMAND_LEN];
    peer.read_exact(&mut buf).unwrap();
    Command::from_bytes(&buf).expect("valid rtl_tcp command")
}

fn expect_tune(peer: &mut TcpStream, hz: u32) {
    let command = read_command(peer);
    assert_eq!(command.op, CommandOp::SetCenterFreq);
    assert_eq!(command.param, hz);
}

#[test]
fn passive_open_and_retry_ignore_an_inapplicable_converter() {
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    state.network.host = "127.0.0.1".into();
    state.network.port = listener.local_addr().unwrap().port();
    state.source_type = SourceType::RtlTcp;
    state.rtl_tcp.requested_role = Role::Listen;
    state.center_freq = 4_235_000.0;
    state.converter_offset_hz = -20_000_000.0;
    source::open_source(&mut state, &tx).unwrap();
    state.running = true;
    let mut peer = accept_receiver(&listener, &state);
    assert_eq!(read_command(&mut peer).op, CommandOp::SetSampleRate);
    handle_command(&mut state, &tx, UiToDsp::RetryRtlTcpNow);
    let mut peer = accept_receiver(&listener, &state);
    assert_eq!(read_command(&mut peer).op, CommandOp::SetSampleRate);
    assert_eq!(state.center_freq, 4_235_000.0);
    assert_eq!(state.converter_offset_hz, -20_000_000.0);
    stop_source(&mut state, &tx, Ended::StopCommand);
}

#[test]
fn rtl_tcp_rejects_invalid_converter_before_connecting() {
    let (tx, _rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_type = SourceType::RtlTcp;
    state.converter_offset_hz = f64::NAN;
    let error = source::open_source(&mut state, &tx).unwrap_err();
    assert!(error.contains("non-finite converter offset"), "{error}");
    assert!(state.source.is_none());
}

#[test]
fn single_pass_requires_a_live_tunable_source() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.running = true;
    state.center_freq = f64::from(ORIGINAL);
    state.source = Some(Box::new(sdr_source_network::RtlTcpSource::new(
        "127.0.0.1",
        1234,
    )));
    for kind in [SourceType::RtlTcp, SourceType::Network, SourceType::File] {
        state.source_type = kind;
        handle_command(
            &mut state,
            &tx,
            UiToDsp::TryWefaxTune {
                id: 17,
                freq_hz: 4_235_000,
            },
        );
        assert!(rx.try_iter().any(|msg| matches!(
            msg,
            DspToUi::WefaxTuneResult {
                id: 17,
                result: Err(_),
                told: false,
            }
        )));
        assert_eq!(state.center_freq, f64::from(ORIGINAL));
        let replay = state
            .source
            .as_ref()
            .unwrap()
            .rtl_tcp_sticky_snapshot()
            .unwrap();
        assert_eq!(replay.replay_mask, 0);
    }
}

#[test]
fn converter_changes_only_the_hardware_tune_on_open_click_and_retry() {
    const OFFSET: u32 = 120_000_000;
    const RF: u32 = 4_235_000;
    const NEXT_RF: u32 = 6_340_500;
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    state.network.host = "127.0.0.1".into();
    state.network.port = listener.local_addr().unwrap().port();
    state.source_type = SourceType::RtlTcp;
    state.center_freq = f64::from(RF);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetConverterOffset(f64::from(OFFSET)),
    );
    source::open_source(&mut state, &tx).unwrap();
    state.running = true;
    let mut peer = accept_receiver(&listener, &state);
    expect_tune(&mut peer, RF + OFFSET);
    assert_eq!(read_command(&mut peer).op, CommandOp::SetSampleRate);

    // A spectrum click only moves the digital VFO. A subsequent 1 Hz
    // nudge on the dial must be the very next command on the wire.
    handle_command(&mut state, &tx, UiToDsp::SetVfoOffset(500.0));
    assert_eq!(
        state.center_freq + state.channel.vfo_offset,
        f64::from(RF + 500)
    );
    handle_command(&mut state, &tx, tune_request(f64::from(RF + 501)));
    expect_tune(&mut peer, RF + 501 + OFFSET);
    assert_eq!(state.center_freq, f64::from(RF + 501));
    assert_eq!(state.channel.vfo_offset, 0.0);

    handle_command(&mut state, &tx, UiToDsp::RetryRtlTcpNow);
    let mut peer = accept_receiver(&listener, &state);
    expect_tune(&mut peer, RF + 501 + OFFSET);
    assert_eq!(read_command(&mut peer).op, CommandOp::SetSampleRate);
    handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(f64::from(PASS)));
    expect_tune(&mut peer, PASS + OFFSET);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::RestoreSatelliteTune(f64::from(RF)),
    );
    expect_tune(&mut peer, RF + OFFSET);
    check_live_scan_tune(&mut state, &tx, &rx, &mut peer, NEXT_RF, OFFSET);
    handle_command(&mut state, &tx, UiToDsp::SetConverterOffset(0.0));
    expect_tune(&mut peer, NEXT_RF);
    assert_eq!(state.center_freq, f64::from(NEXT_RF));
    stop_source(&mut state, &tx, Ended::StopCommand);
}

fn check_live_scan_tune(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    rx: &mpsc::Receiver<DspToUi>,
    peer: &mut TcpStream,
    rf: u32,
    offset: u32,
) {
    handle_command(
        state,
        tx,
        UiToDsp::TryWefaxTune {
            id: 18,
            freq_hz: u64::from(rf),
        },
    );
    assert!(rx.try_iter().any(|msg| matches!(
        msg,
        DspToUi::WefaxTuneResult {
            id: 18,
            result: Ok(()),
            told: false,
        }
    )));
    expect_tune(peer, rf + offset);
    assert_eq!(state.center_freq, f64::from(rf));
}

fn queue_return_during_outage(tx: &mpsc::Sender<DspToUi>, state: &mut DspState) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    state.network.port = port;
    state.source_type = SourceType::RtlTcp;
    let mut source = sdr_source_network::RtlTcpSource::new("127.0.0.1", port);
    source.start().unwrap();
    state.source = Some(Box::new(source));
    state.running = true;
    let mut peer = accept_receiver(&listener, state);
    handle_command(state, tx, UiToDsp::TrySatelliteTune(f64::from(PASS)));
    expect_tune(&mut peer, PASS);
    drop(peer);
    wait_until(
        || match state.source.as_ref()?.rtl_tcp_connection_state()? {
            RtlTcpConnectionState::Retrying { .. } => Some(()),
            _ => None,
        },
    );
    handle_command(
        state,
        tx,
        UiToDsp::RestoreSatelliteTune(f64::from(ORIGINAL)),
    );
    listener
}

#[test]
fn wefax_manual_retry_sends_the_saved_frequency_first() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let listener = queue_return_during_outage(&tx, &mut state);
    handle_command(&mut state, &tx, UiToDsp::RetryRtlTcpNow);
    let mut peer = accept_receiver(&listener, &state);
    expect_tune(&mut peer, ORIGINAL);
    assert_eq!(read_command(&mut peer).op, CommandOp::SetSampleRate);
    assert_eq!(state.center_freq, f64::from(PASS));
    poll_rtl_tcp_connection_state(&mut state, &tx);
    expect_tune(&mut peer, ORIGINAL);
    assert!(
        drain(&rx)
            .iter()
            .any(|e| matches!(e, DspToUi::SatelliteTuneRestored))
    );
    assert_eq!(state.center_freq, f64::from(ORIGINAL));
    stop_source(&mut state, &tx, Ended::StopCommand);
}

#[test]
fn wefax_reconnect_replays_the_return_tune_and_requires_a_live_write() {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let listener = queue_return_during_outage(&tx, &mut state);
    assert!(matches!(
        drain(&rx).as_slice(),
        [DspToUi::SatelliteTuneResult(Ok(()))]
    ));
    assert!(state.running && state.wefax.handoff.is_some());
    assert_eq!(state.center_freq, f64::from(PASS));
    let mut peer = accept_receiver(&listener, &state);
    expect_tune(&mut peer, ORIGINAL);
    poll_rtl_tcp_connection_state(&mut state, &tx);
    expect_tune(&mut peer, ORIGINAL);
    assert!(matches!(rx.try_recv(), Ok(DspToUi::SatelliteTuneRestored)));
    assert_eq!(state.center_freq, f64::from(ORIGINAL));
    assert!(state.running && state.wefax.handoff.is_none());
    stop_source(&mut state, &tx, Ended::StopCommand);
}
