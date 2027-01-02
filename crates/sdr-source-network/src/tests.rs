use super::*;
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// A raw IQ stream has no tuner and keeps no gain. A gain edit is
/// accepted, as its two halves are.
#[test]
fn a_gain_profile_is_accepted_without_a_tuner() {
    let mut source = NetworkSource::new("127.0.0.1", 0, Protocol::Udp);
    source.set_gain_profile(true, 149).expect("accepted");
}

#[test]
fn test_convert_int16() {
    let raw: [u8; 8] = [
        0xff, 0x7f, // re = 32767
        0x00, 0x80, // im = -32768
        0x00, 0x00, // re = 0
        0x00, 0x00, // im = 0
    ];
    let mut output = [Complex::default(); 2];
    convert_samples(&raw, &mut output, SampleFormat::Int16, 2);
    assert!((output[0].re - 1.0).abs() < 0.001);
    assert!((output[0].im - (-1.0)).abs() < 0.001);
    assert!((output[1].re).abs() < 0.001);
}

#[test]
fn test_convert_float32() {
    let re_bytes = 0.5_f32.to_le_bytes();
    let im_bytes = (-0.25_f32).to_le_bytes();
    let mut raw = [0u8; 8];
    raw[0..4].copy_from_slice(&re_bytes);
    raw[4..8].copy_from_slice(&im_bytes);

    let mut output = [Complex::default(); 1];
    convert_samples(&raw, &mut output, SampleFormat::Float32, 1);
    assert!((output[0].re - 0.5).abs() < 1e-6);
    assert!((output[0].im - (-0.25)).abs() < 1e-6);
}

/// #744 (CR round 1 on PR #793) — a slow resolver must not hold
/// `start()` past the connect timeout.
#[test]
fn resolution_is_bounded_by_the_deadline() {
    const SLOW_RESOLVER: Duration = Duration::from_millis(500);
    const DEADLINE: Duration = Duration::from_millis(100);
    let mut resolver = DeadlineResolver::default();
    let started = Instant::now();
    let err = resolver
        .resolve(
            "slow:1",
            move || {
                std::thread::sleep(SLOW_RESOLVER);
                Ok(Vec::new())
            },
            Instant::now() + DEADLINE,
        )
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        started.elapsed() < SLOW_RESOLVER,
        "must not wait for the resolver"
    );
}

/// #744 (CR round 2 on PR #793) — a lookup that timed out is reused by
/// the next call for the same target instead of spawning another
/// thread, so repeated starts cannot accumulate resolver threads.
#[test]
fn resolver_is_single_flight_per_target() {
    const SLOW_RESOLVER: Duration = Duration::from_millis(300);
    const FIRST_DEADLINE: Duration = Duration::from_millis(50);
    const SECOND_DEADLINE: Duration = Duration::from_secs(2);
    let first_result: Vec<SocketAddr> = vec!["192.0.2.1:1".parse().unwrap()];
    let second_result: Vec<SocketAddr> = vec!["192.0.2.2:2".parse().unwrap()];
    let mut resolver = DeadlineResolver::default();
    let expected = first_result.clone();
    let err = resolver
        .resolve(
            "same:1",
            move || {
                std::thread::sleep(SLOW_RESOLVER);
                Ok(first_result)
            },
            Instant::now() + FIRST_DEADLINE,
        )
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    // Same target: the in-flight lookup's answer comes back, and the
    // new closure is never run.
    let got = resolver
        .resolve(
            "same:1",
            move || Ok(second_result),
            Instant::now() + SECOND_DEADLINE,
        )
        .unwrap();
    assert_eq!(got, expected, "the first (in-flight) lookup must be reused");
    assert!(
        resolver.in_flight.is_none(),
        "completed lookups are released"
    );
}

/// #744 (CR round 1 on PR #793) — several unreachable addresses share
/// ONE connect timeout instead of each getting the full budget.
#[test]
fn multiple_unreachable_addresses_share_one_deadline() {
    // TEST-NET-1 (RFC 5737): never routable, so connects hang until
    // the timeout on hosts with a default route — and fail fast
    // without one. Either way the total must stay under one budget.
    const TOTAL_BUDGET: Duration = Duration::from_millis(300);
    const SLACK: Duration = Duration::from_millis(250);
    let addrs = [
        "192.0.2.1:9".parse::<SocketAddr>().unwrap(),
        "192.0.2.2:9".parse::<SocketAddr>().unwrap(),
        "192.0.2.3:9".parse::<SocketAddr>().unwrap(),
    ];
    let started = Instant::now();
    let result = connect_any_with_deadline(&addrs, Instant::now() + TOTAL_BUDGET);
    assert!(result.is_err());
    assert!(
        started.elapsed() < TOTAL_BUDGET + SLACK,
        "three addresses took {:?}; each must only get the remaining budget",
        started.elapsed()
    );
}

/// #744 — a silent TCP peer must not park the DSP thread inside
/// `read_samples`: the read times out and reports "no data".
#[test]
fn tcp_read_times_out_instead_of_hanging() {
    const READ_TIMEOUT: Duration = Duration::from_millis(200);
    const RETURN_DEADLINE: Duration = Duration::from_secs(1);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (_sock, _) = listener.accept().unwrap();
        std::thread::sleep(Duration::from_secs(2));
    });
    let mut source = NetworkSource::new(&addr.ip().to_string(), addr.port(), Protocol::TcpClient);
    source.set_timeouts(DEFAULT_NETWORK_CONNECT_TIMEOUT, READ_TIMEOUT);
    source.start().unwrap();
    let mut out = vec![Complex::default(); 1024];
    let started = Instant::now();
    let n = source
        .read_samples(&mut out, READ_TIMEOUT)
        .unwrap()
        .sample_count();
    assert_eq!(n, 0, "a timeout is \"no data\", not an error");
    assert!(
        started.elapsed() < RETURN_DEADLINE,
        "read must return at the timeout"
    );
    source.stop().unwrap();
    let _ = server.join();
}

/// #744 — the UDP receive buffer was sized from the caller's output
/// slice, so a datagram larger than it was silently truncated by
/// `recvfrom`. The whole datagram must be received and the samples
/// the caller could not take are carried to the next call.
#[test]
fn udp_large_datagram_is_not_truncated() {
    // Int8 → 60 000 bytes: above the old 32 kB truncation point (output
    // slice × sample size) and under the 65 507-byte UDP maximum.
    const DATAGRAM_SAMPLES: usize = 30_000;
    const OUTPUT_SAMPLES: usize = 16_384;
    const READ_TIMEOUT: Duration = Duration::from_millis(500);
    /// Int8 complex sample: one I byte + one Q byte.
    const INT8_COMPLEX_BYTES: usize = 2;
    /// Payload byte cycle — prime, so no 2-byte pattern repeats early.
    const PAYLOAD_CYCLE: usize = 251;
    // Port 0: the OS assigns one and NetworkSource holds it from
    // bind onward, so nothing can claim it in between.
    let mut source = NetworkSource::new("127.0.0.1", 0, Protocol::Udp);
    source.set_sample_format(SampleFormat::Int8);
    source.set_timeouts(DEFAULT_NETWORK_CONNECT_TIMEOUT, READ_TIMEOUT);
    source.start().unwrap();
    let port = source.local_addr().expect("bound").port();

    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let payload: Vec<u8> = (0..DATAGRAM_SAMPLES * INT8_COMPLEX_BYTES)
        .map(|i| (i % PAYLOAD_CYCLE) as u8)
        .collect();
    sender
        .send_to(&payload, ("127.0.0.1", port))
        .expect("loopback accepts a 60 kB datagram");

    let mut out = vec![Complex::default(); OUTPUT_SAMPLES];
    let mut total = 0;
    loop {
        let n = source
            .read_samples(&mut out, READ_TIMEOUT)
            .unwrap()
            .sample_count();
        if n == 0 {
            break;
        }
        // Every sample must be the right I/Q pair from the payload —
        // a path that reordered or corrupted bytes while keeping the
        // count would otherwise pass.
        for (i, sample) in out[..n].iter().enumerate() {
            let offset = (total + i) * INT8_COMPLEX_BYTES;
            let expected_re = f32::from(payload[offset] as i8) / 128.0;
            let expected_im = f32::from(payload[offset + 1] as i8) / 128.0;
            assert!(
                (sample.re - expected_re).abs() < f32::EPSILON,
                "sample {} re",
                total + i
            );
            assert!(
                (sample.im - expected_im).abs() < f32::EPSILON,
                "sample {} im",
                total + i
            );
        }
        total += n;
    }
    assert_eq!(
        total, DATAGRAM_SAMPLES,
        "every sample of the datagram is delivered"
    );
}

/// #744 — the hostname is the local bind address for UDP (SDR++
/// semantics), not ignored in favour of 0.0.0.0.
#[test]
fn udp_binds_to_the_configured_host() {
    let mut source = NetworkSource::new("127.0.0.1", 0, Protocol::Udp);
    source.start().unwrap();
    let local = source.local_addr().expect("bound");
    assert_eq!(local.ip().to_string(), "127.0.0.1");
    assert_ne!(local.port(), 0, "the OS assigned a real port");
}

/// #744 — changing the sample format mid-session must drop stale
/// partial-sample bytes, or every later pair is shifted (I/Q swap).
#[test]
fn set_sample_format_clears_the_carry_buffer() {
    let mut source = NetworkSource::new("localhost", 1234, Protocol::TcpClient);
    source.carry_buf.extend_from_slice(&[1, 2, 3]);
    source.set_sample_format(SampleFormat::Float32);
    assert_eq!(source.carry_buf, [] as [u8; 0]);
}

#[test]
fn test_new() {
    let source = NetworkSource::new("localhost", 1234, Protocol::Udp);
    assert_eq!(source.name(), "Network");
    assert_eq!(source.carry_buf, [] as [u8; 0]);
}

#[test]
fn test_carry_buf_cleared_on_start_stop() {
    let mut source = NetworkSource::new("localhost", 1234, Protocol::Udp);
    source.carry_buf.push(0x42);
    // Stop clears carry buffer
    source.stop().unwrap();
    assert_eq!(source.carry_buf, [] as [u8; 0]);
}

/// The error goes to the log and to the screen. What stands before the host
/// can be a name and a password (#1261).
#[test]
fn an_address_that_does_not_resolve_is_named_without_credentials() {
    for protocol in [Protocol::TcpClient, Protocol::Udp] {
        let mut source = NetworkSource::new("jo:p@ss@radio.local", 7355, protocol);
        // The answer of a lookup that has ended, so that no name is looked up.
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(Vec::new())).unwrap();
        source.resolver.in_flight = Some(("jo:p@ss@radio.local:7355".into(), rx));
        let error = source.start().expect_err("no address").to_string();
        assert_eq!(error, "IO error: no address resolved for radio.local");
    }
}

/// So is a lookup that the system refuses. A zero byte is in no host name, so
/// nobody is asked for it.
#[test]
fn a_lookup_that_fails_names_no_credentials() {
    for protocol in [Protocol::TcpClient, Protocol::Udp] {
        let mut source = NetworkSource::new("jo:pass@radio\0.local", 7355, protocol);
        let error = source.start().expect_err("no such name").to_string();
        assert!(!error.contains("jo") && !error.contains("pass"), "{error}");
    }
}

/// So is a lookup that takes too long.
#[test]
fn a_lookup_that_takes_too_long_names_no_credentials() {
    let mut source = NetworkSource::new("jo:pass@radio.local", 7355, Protocol::TcpClient);
    source.set_timeouts(Duration::ZERO, Duration::ZERO);
    let (_tx, rx) = std::sync::mpsc::channel();
    source.resolver.in_flight = Some(("jo:pass@radio.local:7355".into(), rx));
    let error = source.start().expect_err("too long").to_string();
    assert!(error.contains("timeout"), "{error}");
    assert!(!error.contains("jo") && !error.contains("pass"), "{error}");
}
