use std::{
    ffi::CString,
    io::Write,
    sync::{Once, OnceLock},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use gstreamer::glib::{self, translate::from_glib_full};

pub(super) fn register_tls_module() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        unsafe extern "C" {
            fn g_io_openssl_load(module: *mut gio_sys::GIOModule);
        }
        // The bundled SDK exports the static GIO module. GLib loads it with
        // a null module pointer for static registration.
        unsafe { g_io_openssl_load(std::ptr::null_mut()) };
    });
}

pub(super) fn prepare_tls_database() -> anyhow::Result<()> {
    static PREPARED: OnceLock<Result<(), String>> = OnceLock::new();
    PREPARED
        .get_or_init(|| load_tls_database().map_err(|error| error.to_string()))
        .as_ref()
        .copied()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

fn load_tls_database() -> anyhow::Result<()> {
    let cache = glib::user_cache_dir();
    std::fs::create_dir_all(&cache)?;
    let path = cache.join("lianyin-gstreamer-roots.pem");
    let mut pem = tempfile::NamedTempFile::new_in(cache)?;
    for certificate in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        writeln!(pem, "-----BEGIN CERTIFICATE-----")?;
        for line in STANDARD.encode(certificate.as_ref()).as_bytes().chunks(64) {
            pem.write_all(line)?;
            pem.write_all(b"\n")?;
        }
        writeln!(pem, "-----END CERTIFICATE-----")?;
    }
    pem.persist(&path)?;
    let path = CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut error = std::ptr::null_mut();
    // GIO references the installed database. Release our constructor's
    // reference after handing it over, and take ownership of any GError.
    unsafe {
        let backend = gio_sys::g_tls_backend_get_default();
        let database = gio_sys::g_tls_file_database_new(path.as_ptr(), &mut error);
        if !error.is_null() {
            let error: glib::Error = from_glib_full(error);
            return Err(error.into());
        }
        anyhow::ensure!(!database.is_null(), "Could not load the GStreamer trust roots");
        gio_sys::g_tls_backend_set_default_database(backend, database.cast());
        glib::gobject_ffi::g_object_unref(database.cast());
    }
    Ok(())
}

pub(super) fn register_plugins() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        macro_rules! register {
            ($($plugin:ident),+ $(,)?) => {
                unsafe extern "C" { $(fn $plugin();)+ }
                // The SDK provides these static registration functions. The
                // caller has initialized GStreamer before entering this Once.
                unsafe { $($plugin();)+ }
            };
        }
        register!(
            gst_plugin_coreelements_register,
            gst_plugin_app_register,
            gst_plugin_playback_register,
            gst_plugin_typefindfunctions_register,
            gst_plugin_audioconvert_register,
            gst_plugin_soup_register,
            gst_plugin_icydemux_register,
            gst_plugin_adaptivedemux2_register,
            gst_plugin_mpegtsdemux_register,
            gst_plugin_audioparsers_register,
            gst_plugin_isomp4_register,
            gst_plugin_mpg123_register,
            gst_plugin_id3demux_register,
            gst_plugin_wavparse_register,
            gst_plugin_aiff_register,
            gst_plugin_flac_register,
            gst_plugin_apetag_register,
            gst_plugin_wavpack_register,
            gst_plugin_ogg_register,
            gst_plugin_opus_register,
            gst_plugin_vorbis_register,
            gst_plugin_adpcmdec_register,
            gst_plugin_alaw_register,
            gst_plugin_mulaw_register,
            gst_plugin_matroska_register,
            gst_plugin_libav_register,
        );
    });
}
