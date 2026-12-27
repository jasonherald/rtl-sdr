use super::*;
use sdr_pipeline::read_contract::{during_wait, idle_read_waits};
use std::io::Write;
use std::net::TcpListener;

#[test]
fn tcp_waits_for_a_whole_pair_then_wakes_on_eof() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let mut source = NetworkSource::new(
        "127.0.0.1",
        listener.local_addr().expect("addr").port(),
        Protocol::TcpClient,
    );
    source.start().expect("connect");
    let (mut peer, _) = listener.accept().expect("accept");
    peer.write_all(&[1]).expect("fragment");
    idle_read_waits(&mut source);
    let result = during_wait(&mut source, || peer.write_all(&[2, 3, 4]).expect("rest"));
    assert_eq!(result.expect("pair"), ReadOutcome::from_count(1));
    let result = during_wait(&mut source, move || drop(peer));
    assert!(
        matches!(result, Err(SourceError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof)
    );
}

#[test]
fn udp_uses_the_callers_budget_and_drains_buffered_pairs() {
    let mut source = NetworkSource::new("127.0.0.1", 0, Protocol::Udp);
    source.start().expect("bind");
    let peer = UdpSocket::bind("127.0.0.1:0").expect("sender");
    let addr = source.local_addr().expect("address");
    let mut out = [Complex::default()];
    assert_eq!(
        source.read_samples(&mut out, Duration::ZERO).expect("poll"),
        ReadOutcome::Idle
    );
    idle_read_waits(&mut source);
    let result = during_wait(&mut source, || {
        peer.send_to(&[0; 36], addr).expect("datagram");
    });
    assert_eq!(result.expect("first eight"), ReadOutcome::from_count(8));
    assert_eq!(
        source
            .read_samples(&mut out, Duration::ZERO)
            .expect("carry"),
        ReadOutcome::from_count(1)
    );
}
