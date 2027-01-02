// The `sdr` binary is the GTK4 + libadwaita frontend, which is
// Linux-only and gated behind the `gtk-frontend` cargo feature. On any
// other platform — or on Linux without the `gtk-frontend` feature — we
// provide a stub `main()` that prints a message and exits non-zero so
// the workspace still builds end-to-end without surprising linker
// failures.

#[cfg(all(target_os = "linux", feature = "gtk-frontend"))]
use gtk4::glib;
#[cfg(all(target_os = "linux", feature = "gtk-frontend"))]
use gtk4::prelude::*;

#[cfg(all(target_os = "linux", feature = "gtk-frontend"))]
/// True when a KFD topology node reports the gfx1103 target (Phoenix
/// RDNA3 iGPU — Radeon 760M/780M class). KFD encodes
/// `gfx_target_version` as major·10000 + minor·100 + step, so
/// gfx1103 reads as 110003. A missing KFD sysfs tree (no
/// ROCm-capable GPU, or the amdgpu/amdkfd driver isn't loaded)
/// counts as "not found".
#[cfg(feature = "sherpa-rocm")]
fn rocm_host_has_gfx1103() -> bool {
    /// gfx1103 in KFD's `gfx_target_version` encoding.
    const GFX1103_TARGET_VERSION: &str = "110003";
    let Ok(nodes) = std::fs::read_dir("/sys/class/kfd/kfd/topology/nodes") else {
        return false;
    };
    nodes.filter_map(Result::ok).any(|node| {
        std::fs::read_to_string(node.path().join("properties")).is_ok_and(|props| {
            props.lines().any(|line| {
                line.strip_prefix("gfx_target_version")
                    .is_some_and(|v| v.trim() == GFX1103_TARGET_VERSION)
            })
        })
    })
}

#[cfg(all(target_os = "linux", feature = "gtk-frontend"))]
/// sherpa-rocm environment seeding, called FIRST in `main` before
/// any thread spawns (`set_var` is unsafe once threads exist) and
/// only for variables the user hasn't set. Per issue #858:
/// - `HSA_OVERRIDE_GFX_VERSION=11.0.0`: consumer RDNA3 iGPUs (e.g.
///   the 780M's gfx1103) sit outside `ROCm`'s official gfx targets;
///   gfx1100 is the well-known disguise. Seeded only when a gfx1103
///   device is actually present — spoofing the architecture on any
///   other GPU would select incompatible kernels.
/// - `ORT_MIGRAPHX_MODEL_CACHE_PATH`: unset, the `MIGraphX` EP's
///   compiled-model cache writes to `""` and the failed write
///   hard-aborts the first GPU inference (verified live). A cache
///   dir we can't create is that same abort deferred, so it's a
///   startup error instead — the caller exits with the message.
#[cfg(feature = "sherpa-rocm")]
#[allow(
    unsafe_code,
    reason = "std::env::set_var is unsafe in edition 2024; called first \
              thing in main before any thread spawns, so no concurrent \
              environment access exists — the one place this is sound"
)]
fn seed_rocm_env() -> Result<(), String> {
    if std::env::var_os("HSA_OVERRIDE_GFX_VERSION").is_none() && rocm_host_has_gfx1103() {
        // SAFETY: pre-thread main, no concurrent env access.
        unsafe { std::env::set_var("HSA_OVERRIDE_GFX_VERSION", "11.0.0") };
    }
    if std::env::var_os("ORT_MIGRAPHX_MODEL_CACHE_PATH").is_none() {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            "HOME is unset — cannot derive the MIGraphX model cache path. \
             Set ORT_MIGRAPHX_MODEL_CACHE_PATH to a writable directory (#858)."
                .to_owned()
        })?;
        let dir = std::path::PathBuf::from(home).join(".cache/sdr-rs/migraphx");
        std::fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "cannot create the MIGraphX model cache dir {}: {e}. Without a \
                 writable cache the first GPU inference hard-aborts (#858) — \
                 set ORT_MIGRAPHX_MODEL_CACHE_PATH to a writable directory.",
                dir.display()
            )
        })?;
        // SAFETY: pre-thread main, no concurrent env access.
        unsafe { std::env::set_var("ORT_MIGRAPHX_MODEL_CACHE_PATH", &dir) };
    }
    Ok(())
}

/// Start the standard output with `RUST_LOG`, and the log file. Panics go
/// there too.
fn start_log(log: &sdr_log::LogControl) -> Option<sdr_log::LogGuard> {
    let guard = sdr_log::install(log).inspect_err(|e| eprintln!("sdr-rs: {e}"));
    tracing::info!("sdr-rs starting");
    if let Ok(guard) = &guard {
        guard.log_panics();
    }
    guard.ok()
}

fn main() -> glib::ExitCode {
    #[cfg(feature = "sherpa-rocm")]
    if let Err(msg) = seed_rocm_env() {
        eprintln!("sdr-rs: {msg}");
        return glib::ExitCode::FAILURE;
    }

    // Splash subprocess mode. The sdr-splash controller re-execs us
    // with `--splash` as argv[1] to render a tiny GTK splash window
    // during the otherwise-blocking sherpa init phase. Dispatch BEFORE
    // any mallopt or sherpa init — this is a separate process that
    // does its own GTK setup, completely independent of the parent.
    if std::env::args().nth(1).as_deref() == Some("--splash") {
        let exit_code: i32 = sdr_splash_gtk::run();
        return glib::ExitCode::from(u8::try_from(exit_code).unwrap_or(1));
    }

    // Autostart `.desktop` Exec line passes `--start-hidden` so the
    // app launches into the tray without presenting a window. Per #512.
    let start_hidden = std::env::args().any(|a| a == "--start-hidden");

    // Limit glibc malloc arenas before any threads spawn.
    // Without this, glibc creates up to 8*cores arenas that each keep
    // their high-water mark, causing RSS to grow indefinitely with 40+ threads.
    // Uses mallopt() instead of env var — glibc reads MALLOC_ARENA_MAX
    // at allocator init (before main), so set_var is too late.
    #[cfg(target_env = "gnu")]
    #[allow(unsafe_code)]
    let arena_ok = unsafe {
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        const M_ARENA_MAX: i32 = -8;
        mallopt(M_ARENA_MAX, 4) != 0
    };

    let log = sdr_ui::saved_log_control();
    let log_file = start_log(&log);
    #[cfg(target_env = "gnu")]
    if !arena_ok {
        tracing::warn!("mallopt(M_ARENA_MAX, 4) failed — arena cap not applied");
    }

    let exit_code = run_app(start_hidden, log);
    // Last, so that the file has the end of the app too.
    drop(log_file);
    exit_code
}

fn run_app(start_hidden: bool, log: sdr_log::LogControl) -> glib::ExitCode {
    // Single-instance enforcement. Build the AdwApplication and
    // register it on the session bus BEFORE doing any expensive
    // startup work (sherpa bundle download, splash subprocess, DSP
    // engine spawn). If another sdr-rs is already the primary, the
    // register call marks us remote, we forward an `activate` signal
    // so the existing window raises, and exit 0 cleanly. This avoids
    // two processes racing on the RTL-SDR USB device, config file
    // writes, and sherpa model downloads.
    let app = sdr_ui::build_app_with_options(start_hidden, log);
    if !sdr_ui::register_and_check_primary(&app) {
        return glib::ExitCode::SUCCESS;
    }

    // Initialize the sherpa-onnx host BEFORE GTK is loaded.
    // Drain the event channel until we see Ready or Failed (or the
    // channel disconnects, which means the worker died unexpectedly).
    // A SplashController shows the user live progress for the duration.
    #[cfg(feature = "sherpa")]
    init_sherpa();

    app.run()
}

/// Read the persisted sherpa model selection from the user's
/// config so we initialize the recognizer they actually want.
/// Without this, `init_sherpa_host` always built Zipformer and
/// any other selection in the dropdown only took effect after
/// the user manually round-tripped the dropdown to trigger
/// the runtime reload from PR 5. Confusing UX — the dropdown
/// would show e.g. Parakeet but the recognizer was Zipformer
/// until the user clicked away and back.
#[cfg(feature = "sherpa")]
fn saved_sherpa_model() -> sdr_transcription::SherpaModel {
    use sdr_transcription::SherpaModel;

    let config_path = gtk4::glib::user_config_dir()
        .join("sdr-rs")
        .join("config.json");
    let defaults = serde_json::json!({});
    let mgr = sdr_config::ConfigManager::load(&config_path, &defaults).unwrap_or_else(|e| {
        tracing::warn!("config load failed for sherpa model selection, using default: {e}");
        sdr_config::ConfigManager::in_memory(&defaults)
    });
    let saved_idx = mgr.read(|v| {
        v.get("transcription_sherpa_model")
            .and_then(serde_json::Value::as_u64)
            .and_then(|idx| usize::try_from(idx).ok())
            .unwrap_or(0)
    });
    SherpaModel::ALL
        .get(saved_idx)
        .copied()
        .unwrap_or(SherpaModel::StreamingZipformerEn)
}

/// Create the sherpa-onnx host, and show its progress in the splash.
#[cfg(feature = "sherpa")]
fn init_sherpa() {
    use sdr_splash::SplashController;
    use sdr_transcription::InitEvent;

    let saved_model = saved_sherpa_model();
    tracing::info!(
        ?saved_model,
        "initializing sherpa host with persisted model"
    );

    // Spawn the splash subprocess BEFORE init_sherpa_host. If the
    // model is already cached, the recognizer creation takes ~1-2
    // seconds and the splash flickers briefly; if it has to
    // download (~30 seconds for the 256 MB bundle), the splash
    // shows live progress for the duration. Falls back to a no-op
    // controller if the subprocess can't spawn — see
    // SplashController::try_spawn for the failure modes.
    let mut splash = SplashController::try_spawn("Initializing sherpa-onnx...");

    let event_rx = sdr_transcription::init_sherpa_host(saved_model);

    let mut current_component: &'static str = "sherpa-onnx";
    loop {
        match event_rx.recv() {
            Ok(InitEvent::DownloadStart { component }) => {
                tracing::info!(%component, "sherpa download starting");
                current_component = component;
                splash.update_text(&format!("Downloading {component}..."));
            }
            Ok(InitEvent::DownloadProgress { pct }) => {
                tracing::info!(progress_pct = pct, "sherpa download progress");
                splash.update_text(&format!("Downloading {current_component}... {pct}%"));
            }
            Ok(InitEvent::Extracting { component }) => {
                tracing::info!(%component, "sherpa extracting archive");
                current_component = component;
                splash.update_text(&format!("Extracting {component}..."));
            }
            Ok(InitEvent::CreatingRecognizer) => {
                tracing::info!("sherpa creating recognizer");
                splash.update_text("Loading sherpa-onnx recognizer...");
            }
            Ok(InitEvent::Ready) => {
                tracing::info!("sherpa ready");
                break;
            }
            Ok(InitEvent::Failed { message }) => {
                tracing::warn!(%message, "sherpa init failed");
                // Don't update splash text — we're about to drop it.
                // The error will surface in status_label when the
                // user toggles Sherpa transcription.
                break;
            }
            Err(_) => {
                tracing::warn!("sherpa init event channel disconnected");
                break;
            }
        }
    }

    // Drop the splash controller — closes the subprocess.
    drop(splash);
}

#[cfg(any(not(target_os = "linux"), not(feature = "gtk-frontend")))]
fn main() -> std::process::ExitCode {
    eprintln!("sdr-rs: the GTK4 frontend is Linux-only.");
    eprintln!();
    eprintln!("On Linux, install GTK4 + libadwaita and run `cargo run --release`");
    eprintln!("(the `gtk-frontend` feature is enabled by default).");
    std::process::ExitCode::from(1)
}
