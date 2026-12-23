//! Configure the app-local GStreamer registry before graphics or backend workers start.

/// # Safety
/// Call from the desktop process entry point, before starting other threads.
pub unsafe fn configure() {
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    let Some(base) = executable.parent() else { return };
    #[cfg(target_os = "macos")]
    let (plugins, scanner, gio) = (
        "runtime/lib/gstreamer-1.0",
        "runtime/libexec/gstreamer-1.0/gst-plugin-scanner",
        "runtime/lib/gio/modules",
    );
    #[cfg(target_os = "windows")]
    let (plugins, scanner, gio) = ("runtime/plugins", "gst-plugin-scanner.exe", "runtime/gio");
    let plugins = base.join(plugins);
    if plugins.is_dir() {
        // The private runtime has the same layout for GUI and Headless.
        unsafe {
            std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", plugins);
            std::env::set_var("GST_PLUGIN_SCANNER_1_0", base.join(scanner));
            std::env::set_var("GIO_EXTRA_MODULES", base.join(gio));
        }
    }
}
