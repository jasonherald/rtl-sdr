//! The lines of the connection manager. It runs on the test's own thread,
//! because the capture hears only that one.
use super::*;
use crate::rtl_tcp::log::Link;
use sdr_types::diag;
use sdr_types::log_capture::{LogLine, capture};
use tracing::Level;

const DIAGNOSTIC: &str = "info,diag=debug";
const FIRST_RETRY_MS: &str = "1000";
const FAILED: &str = "rtl_tcp connect failed";

/// Run the manager of `source` until it returns, and keep the lines about
/// its connection.
fn managed(source: &RtlTcpSource) -> Vec<LogLine> {
    let shared = Arc::clone(&source.shared);
    let (host, config) = (source.host.clone(), source.config.clone());
    let run = || connection_manager(host, source.port, shared, config);
    let mut lines = capture(DIAGNOSTIC, run).1;
    lines.retain(|line| line.target == diag::SOURCE || line.message == FAILED);
    lines
}

fn number(line: &LogLine, field: &str) -> u64 {
    let value = line.field(field).expect(field);
    value.parse().expect("whole milliseconds")
}

/// The server closes the first connection. In the second the app stops.
#[test]
fn a_lost_connection_is_told_from_a_stop_and_its_outage_is_measured() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let source = RtlTcpSource::new(&addr.ip().to_string(), addr.port());
    let shared = Arc::clone(&source.shared);
    let server = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        first.write_all(&rtlx_test_dongle_info()).unwrap();
        drop(first);
        let (mut second, _) = listener.accept().unwrap();
        second.write_all(&rtlx_test_dongle_info()).unwrap();
        // The state is set after the header has been read.
        let connected = || {
            let state = shared.state.lock().unwrap();
            matches!(*state, ConnectionState::Connected { .. })
        };
        let in_time = wait_until(RTLX_TEST_STATE_DEADLINE, connected);
        // First, or a failure would leave the client running for good.
        shared.shutdown.store(true, Ordering::Relaxed);
        assert!(in_time);
    });
    let lines = managed(&source);
    join_server(server);
    let messages: Vec<_> = lines.iter().map(|line| line.message.as_str()).collect();
    let (connected, ended) = ("rtl_tcp connected", "rtl_tcp connection ended");
    assert_eq!(messages, [connected, ended, connected, ended]);
    assert!(lines.iter().all(|line| line.level == Level::DEBUG));

    let gains = RTLX_TEST_GAIN_COUNT.to_string();
    assert_eq!(lines[0].field("tuner"), Some("R820t"));
    assert_eq!(lines[0].field("gain_count"), Some(gains.as_str()));
    assert_eq!(lines[0].field("outage_ms"), None);
    assert_eq!(lines[1].field("reason"), Some("lost"));
    assert_eq!(lines[1].field("retry_in_ms"), Some(FIRST_RETRY_MS));
    assert!(number(&lines[2], "outage_ms") >= number(&lines[1], "retry_in_ms"));
    assert!(number(&lines[2], "connect_ms") < number(&lines[2], "outage_ms"));
    assert_eq!(lines[3].field("reason"), Some("stopped"));
    assert_eq!(lines[3].field("retry_in_ms"), None);
}

#[test]
fn a_failed_attempt_says_when_the_next_one_comes() {
    // Nobody can listen on port 0, so this is refused for certain.
    let source = RtlTcpSource::new("127.0.0.1", 0);
    let shared = Arc::clone(&source.shared);
    let stopper = thread::spawn(move || {
        let retrying = || {
            let state = shared.state.lock().unwrap();
            matches!(*state, ConnectionState::Retrying { .. })
        };
        let in_time = wait_until(RTLX_TEST_STATE_DEADLINE, retrying);
        shared.shutdown.store(true, Ordering::Relaxed);
        assert!(in_time);
    });
    let lines = managed(&source);
    stopper.join().expect("the client retries");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].level, Level::WARN);
    assert_eq!(lines[0].field("retry_in_ms"), Some(FIRST_RETRY_MS));
    assert!(lines[0].field("connect_ms").is_some());
}

/// A wrong key ends the attempts. Neither the key nor a name and a password
/// before the host is in any line.
#[test]
fn a_final_refusal_has_no_next_attempt_and_no_line_has_a_secret() {
    const KEY: &[u8] = b"hush";
    let (listener, mut config) = rtlx_test_listener_and_config();
    config.auth_key = Some(KEY.to_vec());
    let port = listener.local_addr().unwrap().port();
    let (server, _hello) = rtlx_serve_one_with(listener, |sock, _| {
        let mut key = [0u8; 2 + KEY.len()];
        sock.read_exact(&mut key).expect("the key and its length");
        ServerExtension {
            codec: Codec::None,
            granted_role: None,
            status: Status::AuthFailed,
            version: PROTOCOL_VERSION,
        }
    });
    let source = RtlTcpSource::with_config("127.0.0.1", port, config);
    let refused = managed(&source);
    join_server(server);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].message.ends_with("failed"));
    assert_eq!(refused[0].field("retry_in_ms"), None);

    // No name is looked up for this one.
    let source = RtlTcpSource::new("jo:hush@radio.local", port);
    let link = Link::new(&source.shared, &source.host, port);
    let error = SourceError::TemporarilyUnavailable("no answer".into());
    let unresolved = capture(DIAGNOSTIC, || link.failed(&error, 0, false)).1;
    assert_eq!(unresolved[0].field("host"), Some("radio.local"));
    let text = format!("{refused:?}{unresolved:?}");
    // The key as text, as hex and as bytes.
    for secret in ["hush", "68757368", "104, 117", "jo:"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}
