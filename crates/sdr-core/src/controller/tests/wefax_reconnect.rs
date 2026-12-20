use super::*;
use sdr_server_rtltcp::protocol::{COMMAND_LEN, Command, CommandOp, DongleInfo, TunerTypeCode};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);
const ORIGINAL: u32 = 14_230_000;
const PASS: u32 = 137_900_000;

fn wait_until<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for rtl_tcp");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn accept_receiver(listener: &TcpListener, state: &DspState) -> TcpStream {
    let (mut peer, _) = wait_until(|| listener.accept().ok());
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(TIMEOUT)).unwrap();
    let info = DongleInfo {
        tuner: TunerTypeCode::R820t,
        gain_count: 29,
    };
    peer.write_all(&info.to_bytes()).unwrap();
    wait_until(
        || match state.source.as_ref()?.rtl_tcp_connection_state()? {
            RtlTcpConnectionState::Connected { .. } => Some(()),
            _ => None,
        },
    );
    peer
}

fn expect_tune(peer: &mut TcpStream, hz: u32) {
    let mut buf = [0; COMMAND_LEN];
    peer.read_exact(&mut buf).unwrap();
    assert_eq!(
        buf,
        Command {
            op: CommandOp::SetCenterFreq,
            param: hz
        }
        .to_bytes()
    );
}

#[test]
fn wefax_reconnect_replays_the_return_tune_and_requires_a_live_write() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    let mut source = sdr_source_network::RtlTcpSource::new("127.0.0.1", port);
    source.start().unwrap();
    state.source = Some(Box::new(source));
    state.running = true;
    let mut peer = accept_receiver(&listener, &state);
    handle_command(&mut state, &tx, UiToDsp::TrySatelliteTune(f64::from(PASS)));
    expect_tune(&mut peer, PASS);
    drop(peer);
    wait_until(
        || match state.source.as_ref()?.rtl_tcp_connection_state()? {
            RtlTcpConnectionState::Retrying { .. } => Some(()),
            _ => None,
        },
    );
    handle_command(
        &mut state,
        &tx,
        UiToDsp::RestoreSatelliteTune(f64::from(ORIGINAL)),
    );
    assert!(matches!(
        drain(&rx).as_slice(),
        [DspToUi::SatelliteTuneResult(Ok(()))]
    ));
    assert!(state.running && state.wefax_handoff.is_some());
    assert_eq!(state.center_freq, f64::from(PASS));
    let mut peer = accept_receiver(&listener, &state);
    expect_tune(&mut peer, ORIGINAL);
    poll_rtl_tcp_connection_state(&mut state, &tx);
    expect_tune(&mut peer, ORIGINAL);
    assert!(matches!(rx.try_recv(), Ok(DspToUi::SatelliteTuneRestored)));
    assert_eq!(state.center_freq, f64::from(ORIGINAL));
    assert!(state.running && state.wefax_handoff.is_none());
    stop_source(&mut state, &tx);
}
