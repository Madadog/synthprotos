//! What only Android needs: logging to logcat, where the app keeps its data,
//! and the Java calls (through JNI) for storage and microphone permissions.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use jni::objects::{JObject, JString, JValue};
use jni::strings::JNIString;
use jni::{jni_sig, jni_str, Env, JavaVM};
use winit::platform::android::activity::AndroidApp;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static APP: OnceLock<AndroidApp> = OnceLock::new();

/// Set up logging and remember the app's private data folder.
pub fn init(app: &AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_tag("woodshed").with_max_level(log::LevelFilter::Info));
    std::panic::set_hook(Box::new(|info| log::error!("{info}")));
    if let Some(dir) = app.internal_data_path() {
        let _ = DATA_DIR.set(dir);
    }
    let _ = APP.set(app.clone());
}

/// The part of the window that the status and navigation bars leave
/// uncovered, in points. The activity's surface fills the whole screen,
/// bars included.
pub fn safe_area(ctx: &eframe::egui::Context) -> Option<eframe::egui::Rect> {
    use eframe::egui::{pos2, Rect};
    let r = APP.get()?.content_rect();
    let scale = ctx.pixels_per_point();
    let rect = Rect::from_min_max(pos2(r.left as f32, r.top as f32) / scale, pos2(r.right as f32, r.bottom as f32) / scale);
    (rect.width() > 0.0 && rect.height() > 0.0).then_some(rect)
}

/// The app's private folder, where settings, playlists and per-track
/// sessions are kept (the desktop's `~/.local/share/woodshed`).
pub fn data_dir() -> Option<PathBuf> {
    DATA_DIR.get().cloned()
}

/// Run `f` with the JNI environment and the activity. Any Java exception is
/// cleared and logged, and gives `None`.
fn with_activity<R>(f: impl for<'j> FnOnce(&mut Env<'j>, &JObject<'j>) -> jni::errors::Result<R>) -> Option<R> {
    // ndk-context's context is the Application; starting activities and
    // asking for permissions need the Activity itself.
    let raw_activity = APP.get()?.activity_as_ptr() as jni::sys::jobject;
    // SAFETY: android-activity sets up the VM before `android_main`, and
    // the activity object stays valid while the activity runs.
    let vm = unsafe { JavaVM::from_raw(ndk_context::android_context().vm().cast()) };
    let result = vm.attach_current_thread(|env: &mut Env<'_>| -> jni::errors::Result<Option<R>> {
        let activity = unsafe { JObject::from_raw(env, raw_activity) };
        let result = f(env, &activity);
        if env.exception_check() {
            env.exception_describe();
            env.exception_clear();
        }
        Ok(result.map_err(|e| log::warn!("Java call failed: {e}")).ok())
    });
    result.map_err(|e| log::warn!("could not attach to Java: {e}")).ok().flatten()
}

/// The Android version's API level (`Build.VERSION.SDK_INT`).
fn sdk_level() -> i32 {
    static LEVEL: OnceLock<i32> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        with_activity(|env, _| env.get_static_field(jni_str!("android/os/Build$VERSION"), jni_str!("SDK_INT"), jni_sig!("I"))?.i())
            .unwrap_or(0)
    })
}

fn has_permission(name: &str) -> bool {
    with_activity(|env, activity| {
        let name = env.new_string(name)?;
        let granted =
            env.call_method(activity, jni_str!("checkSelfPermission"), jni_sig!("(Ljava/lang/String;)I"), &[(&name).into()])?.i()?;
        Ok(granted == 0)
    })
    .unwrap_or(false)
}

/// Show the system prompt for runtime permissions. The answer is not waited
/// for: the caller checks again later.
fn request_permissions(names: &[&str]) {
    with_activity(|env, activity| {
        let string_class = env.find_class(jni_str!("java/lang/String"))?;
        let array = env.new_object_array(names.len() as i32, &string_class, JObject::null())?;
        for (i, name) in names.iter().enumerate() {
            let name = env.new_string(name)?;
            array.set_element(env, i, &name)?;
        }
        env.call_method(activity, jni_str!("requestPermissions"), jni_sig!("([Ljava/lang/String;I)V"), &[(&array).into(), JValue::Int(1)])?;
        Ok(())
    });
}

/// Whether Woodshed may read files anywhere in shared storage.
pub fn has_storage_access() -> bool {
    if sdk_level() >= 30 {
        with_activity(|env, _| {
            env.call_static_method(jni_str!("android/os/Environment"), jni_str!("isExternalStorageManager"), jni_sig!("()Z"), &[])?.z()
        })
        .unwrap_or(false)
    } else {
        has_permission("android.permission.READ_EXTERNAL_STORAGE")
    }
}

/// Ask for access to shared storage. From Android 11 that is the "All files
/// access" page in the system settings; before, the usual permission prompt.
pub fn request_storage_access() {
    if sdk_level() < 30 {
        request_permissions(&["android.permission.READ_EXTERNAL_STORAGE", "android.permission.WRITE_EXTERNAL_STORAGE"]);
        return;
    }
    let open_settings = |action: &str, for_this_app: bool| {
        with_activity(|env, activity| {
            let action = env.new_string(action)?;
            let intent = if for_this_app {
                let package = env.call_method(activity, jni_str!("getPackageName"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
                let package = unsafe { JString::from_raw(env, package.into_raw()) }.try_to_string(env)?;
                let uri = env.new_string(format!("package:{package}"))?;
                let uri = env
                    .call_static_method(jni_str!("android/net/Uri"), jni_str!("parse"), jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"), &[
                        (&uri).into(),
                    ])?
                    .l()?;
                env.new_object(jni_str!("android/content/Intent"), jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"), &[
                    (&action).into(),
                    (&uri).into(),
                ])?
            } else {
                env.new_object(jni_str!("android/content/Intent"), jni_sig!("(Ljava/lang/String;)V"), &[(&action).into()])?
            };
            env.call_method(activity, jni_str!("startActivity"), jni_sig!("(Landroid/content/Intent;)V"), &[(&intent).into()])?;
            Ok(())
        })
    };
    // Some devices have no per-app page; the list of apps does instead.
    if open_settings("android.settings.MANAGE_APP_ALL_FILES_ACCESS_PERMISSION", true).is_none() {
        open_settings("android.settings.MANAGE_ALL_FILES_ACCESS_PERMISSION", false);
    }
}

/// Whether recording is allowed; if not, the permission prompt is shown.
pub fn microphone_allowed() -> bool {
    const RECORD: &str = "android.permission.RECORD_AUDIO";
    let allowed = has_permission(RECORD);
    if !allowed {
        request_permissions(&[RECORD]);
    }
    allowed
}

/// The top of shared storage, usually `/storage/emulated/0`.
pub fn storage_root() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        with_activity(|env, _| {
            let dir = env
                .call_static_method(jni_str!("android/os/Environment"), jni_str!("getExternalStorageDirectory"), jni_sig!("()Ljava/io/File;"), &[])?
                .l()?;
            let path = env.call_method(&dir, JNIString::new("getAbsolutePath"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
            unsafe { JString::from_raw(env, path.into_raw()) }.try_to_string(env)
        })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| Path::new("/storage/emulated/0").to_path_buf())
    })
    .clone()
}
