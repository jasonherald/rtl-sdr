//! Exercise ksni against a private bus and a minimal `StatusNotifierWatcher`.
//! No GTK, display or desktop tray host is required.
#![cfg(target_os = "linux")]

use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dbus::arg::Variant;
use dbus::blocking::{Connection, stdintf::org_freedesktop_dbus::Properties};
use dbus::channel::Sender;
use dbus::{Message, MessageType};
use sdr_tray::{SpawnError, TrayEvent, spawn};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn private_tray_lifecycle() {
    // Start this integration binary again with its own session address.
    // Changing the parent process environment could affect unrelated tests.
    if std::env::var_os("SDR_TRAY_TEST_SESSION").is_none() {
        // On Linux the live parent's proc entry pins the running image even
        // if a concurrent build replaces the executable in the target dir.
        let test_binary = format!("/proc/{}/exe", std::process::id());
        let child = Command::new("dbus-run-session")
            .arg("--")
            .arg(test_binary)
            .args(["--exact", "private_tray_lifecycle"])
            .env("SDR_TRAY_TEST_SESSION", "1")
            .output()
            .expect("dbus-run-session is required for Linux tray tests");
        assert!(
            child.status.success(),
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    } else {
        check_tray_on_private_bus();
    }
}

fn check_tray_on_private_bus() {
    let (tx, rx) = mpsc::channel();
    assert!(matches!(
        spawn(tx.clone()),
        Err(SpawnError::TrayWatcherUnavailable)
    ));

    let bus = Connection::new_session().expect("private bus");
    bus.request_name(WATCHER, false, false, true)
        .expect("claim watcher");
    // A watcher alone cannot display the icon. Keep the window accessible
    // until the desktop has a registered host.
    let first = tx.clone();
    let unavailable = std::thread::spawn(move || spawn(first));
    register_item(&bus, false);
    assert!(matches!(
        unavailable.join().expect("tray startup without a host"),
        Err(SpawnError::TrayWatcherUnavailable)
    ));

    let worker = std::thread::spawn(move || spawn(tx));
    let name = register_item(&bus, true);
    let mut handle = worker
        .join()
        .expect("tray startup")
        .expect("registered tray");
    assert!(format!("{handle:?}").contains("running: true"));
    let item = bus.with_proxy(&name, "/StatusNotifierItem", TIMEOUT);
    let icons: Vec<(i32, i32, Vec<u8>)> = item.get(ITEM, "IconPixmap").expect("tray icons");
    let sizes: Vec<_> = icons.iter().map(|(w, h, _)| (*w, *h)).collect();
    assert_eq!(sizes, [(16, 16), (22, 22), (32, 32), (48, 48)]);
    item.method_call::<(), _, _, _>(ITEM, "Activate", (0_i32, 0_i32))
        .expect("activate");
    assert!(matches!(
        rx.recv_timeout(TIMEOUT),
        Ok(TrayEvent::ToggleVisibility)
    ));

    handle.shutdown();
    assert!(format!("{handle:?}").contains("running: false"));
    handle.shutdown();
    drop(handle);
    assert!(matches!(
        rx.recv_timeout(TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
}

/// Reply to the two calls required for registration and return the item's bus name.
fn register_item(bus: &Connection, host_registered: bool) -> String {
    let register = next_call(bus);
    assert_eq!(
        register.member().as_deref(),
        Some("RegisterStatusNotifierItem")
    );
    let name = register.read1::<String>().expect("registered name");
    bus.send(register.method_return())
        .expect("acknowledge item");
    bus.channel().flush();

    let query = next_call(bus);
    assert_eq!(query.member().as_deref(), Some("Get"));
    let (interface, property) = query.read2::<String, String>().expect("property request");
    assert_eq!(interface, WATCHER);
    assert_eq!(property, "IsStatusNotifierHostRegistered");
    bus.send(query.method_return().append1(Variant(host_registered)))
        .expect("report host availability");
    bus.channel().flush();
    name
}

fn next_call(bus: &Connection) -> Message {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let message = bus
            .channel()
            .blocking_pop_message(deadline.saturating_duration_since(Instant::now()))
            .expect("read bus")
            .expect("timed out waiting for tray registration");
        if message.msg_type() == MessageType::MethodCall {
            return message;
        }
    }
}
