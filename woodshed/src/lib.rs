//! Woodshed: a music player for transcription and rehearsal.
//!
//! The whole app lives in this library. On the desktop `main.rs` starts it
//! with [`desktop_main`]; on Android the library is built as a shared object
//! whose `android_main` the native activity calls.

#[cfg(target_os = "android")]
mod android;
mod analysis;
mod app;
#[cfg_attr(target_os = "android", allow(dead_code))]
mod bench;
mod display;
mod edit;
mod effects;
mod engine;
mod filedialog;
mod metadata;
mod midi;
mod mix;
mod pitch;
mod playlist_io;
mod project;
mod record;
mod session;
mod track;

#[cfg(not(target_os = "android"))]
use eframe::egui;

/// Whether this is a Wayland desktop that can also run X11 programs.
pub fn wayland_session_with_x11() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    cfg!(target_os = "linux") && (set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET")) && set("DISPLAY")
}

/// The desktop program: `woodshed [files…]`, or `woodshed --benchmark …`.
#[cfg(not(target_os = "android"))]
pub fn desktop_main() -> eframe::Result {
    // A hidden command: measure the multitrack engine instead of opening a window.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--benchmark") {
        if let Err(e) = bench::run(&args[1..]) {
            eprintln!("benchmark failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let files: Vec<_> = std::env::args_os().skip(1).map(std::path::PathBuf::from).collect();
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Woodshed")
            .with_app_id("woodshed")
            .with_inner_size([1200.0, 760.0])
            .with_min_inner_size([640.0, 400.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    // The windowing library does not deliver dropped files on Wayland, so on
    // a Wayland desktop the window is opened through X11 (XWayland) unless
    // the preference says otherwise.
    #[cfg(target_os = "linux")]
    if wayland_session_with_x11() && session::Settings::load().x11_on_wayland {
        options.event_loop_builder = Some(Box::new(|builder| {
            use winit::platform::x11::EventLoopBuilderExtX11 as _;
            builder.with_x11();
        }));
    }
    eframe::run_native("Woodshed", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, files)))))
}

/// Where the native activity hands over to Rust: Woodshed on a phone or tablet.
#[cfg(target_os = "android")]
#[no_mangle]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    android::init(&app);
    let options = eframe::NativeOptions { android_app: Some(app), ..Default::default() };
    if let Err(e) = eframe::run_native("Woodshed", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, Vec::new()))))) {
        log::error!("Woodshed stopped: {e}");
    }
    // The activity has been closed. The process may be kept for a relaunch,
    // but an event loop cannot be made twice in one process, so end it.
    std::process::exit(0);
}
