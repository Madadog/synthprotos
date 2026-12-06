//! The desktop program; the app itself is in the library (lib.rs).

#[cfg(not(target_os = "android"))]
fn main() -> eframe::Result {
    woodshed::desktop_main()
}

/// On Android the activity loads the library itself (see android/).
#[cfg(target_os = "android")]
fn main() {}
