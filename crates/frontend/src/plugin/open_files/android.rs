use std::path::PathBuf;

use jni::{
    EnvUnowned,
    objects::{JClass, JObjectArray, JString},
    refs::IntoAuto,
};
use lianyin_share::frontend_wake::ForegroundActivation;

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_eztools_lianyin_MainActivity_nativeOpenAudio<'local>(
    mut unowned: EnvUnowned<'local>,
    _: JClass<'local>,
    paths: JObjectArray<'local, JString<'local>>,
    skipped: jni::sys::jint,
) {
    let files = unowned
        .with_env(|env| -> jni::errors::Result<Vec<PathBuf>> {
            let len = paths.len(env)?;
            let mut files = Vec::with_capacity(len);
            for i in 0..len {
                let name = paths.get_element(env, i)?.auto();
                files.push(PathBuf::from(name.try_to_string(env)?));
            }
            Ok(files)
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    super::deliver(ForegroundActivation {
        skipped_files: skipped.max(i32::from(files.is_empty())) as usize,
        files,
    });
}
