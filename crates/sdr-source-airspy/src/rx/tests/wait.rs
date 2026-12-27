use super::*;
use sdr_pipeline::read_contract::{during_wait, idle_read_waits as check_idle};
use sdr_pipeline::source_manager::ReadOutcome;
use std::time::Instant;

fn idle() -> AirspySource {
    let mut receiver = Mock::default();
    let mut stream = Stream::start(&mut receiver, 2_500_000).expect("start");
    stream.resume(false);
    settle(&mut receiver, &mut stream, false);
    AirspySource {
        losses: Arc::clone(&stream.losses),
        test_receiver: Some(receiver),
        stream: Some(stream),
        ..AirspySource::new()
    }
}

#[test]
fn idle_read_waits() {
    check_idle(&mut idle());
}

#[test]
fn block_arriving_during_a_wait_returns_promptly() {
    let mut source = idle();
    let mut callback = source
        .test_receiver
        .as_mut()
        .expect("device")
        .callbacks
        .pop()
        .expect("callback");
    let result = during_wait(&mut source, || {
        assert!(callback(&Samples::Float32(&[0.25, -0.25]), 0));
    });
    assert_eq!(result.expect("delivery"), ReadOutcome::from_count(1));
}

#[test]
fn consumer_exit_ends_the_wait() {
    let mut source = idle();
    let callback = source
        .test_receiver
        .as_mut()
        .expect("device")
        .callbacks
        .pop();
    let result = during_wait(&mut source, move || drop(callback));
    assert!(matches!(result, Err(SourceError::ReadFailed(_))));
}

#[test]
fn reader_failure_is_seen_within_one_wait() {
    let mut source = idle();
    let failed = source
        .test_receiver
        .as_ref()
        .expect("receiver")
        .reader_failed
        .clone();
    let wait = Duration::from_millis(60);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(10));
            failed.store(true, Ordering::Release);
        });
        let start = Instant::now();
        let result = source.read_samples(&mut [Complex::default()], wait);
        assert!(matches!(result, Err(SourceError::ReadFailed(_))));
        assert!(start.elapsed() < wait + Duration::from_millis(250));
    });
}
