use super::*;
use crate::tests::unit;

#[test]
fn startup_discards_early_and_delayed_blocks_at_the_applied_rate() {
    for enabled in [false, true] {
        for hz in [2_500_000, 3_000_000, 10_000_000] {
            let session = Session::new(Mock::default(), Some(unit(42)));
            let (mut session, mut stream) = session
                .start(enabled, |_| Ok(hz), Stream::start)
                .expect("startup");
            let events = session.device.events.borrow().clone();
            if enabled {
                assert_eq!(events, ["OFF", "start", "ON"]);
            } else {
                assert_eq!(events, ["OFF", "start"]);
            }
            stream.resume(enabled);
            settle(&mut session.device, &mut stream, enabled);
            deliver(&mut session.device, 4, 0.25);
            assert_eq!(read(&mut stream), Some(Complex::new(0.5, 0.5)));
            session.shutdown().expect("shutdown");
        }
    }
}

#[test]
fn bias_failure_or_an_early_rx_exit_never_returns_a_stream() {
    let unplugged = Ending::of(RxStopReason::Transfer(TransferError::Disconnected));
    for failed_on in [true, false] {
        let device = Mock {
            failed_on,
            dies_at_start: (!failed_on).then_some(unplugged),
            ..Default::default()
        };
        let session = Session::new(device, Some(unit(42)));
        let err = session
            .start(true, |_| Ok(2_500_000), Stream::start)
            .err()
            .expect("setup failed");
        let expected = if failed_on {
            "device busy"
        } else {
            "disconnected"
        };
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn stop_during_settling_does_not_wait_for_a_sample() {
    let (session, stream) = Session::new(Mock::default(), Some(unit(42)))
        .start(true, |_| Ok(10_000_000), Stream::start)
        .expect("start");
    stream.resume(true);
    session.shutdown().expect("stop");
    assert!(matches!(
        stream.blocks.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}
