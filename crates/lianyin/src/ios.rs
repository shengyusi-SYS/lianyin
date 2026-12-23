//! iOS host paths are resolved before logging and StorageOwner initialization.
use std::path::PathBuf;

pub(super) fn data_dir() -> PathBuf {
    PathBuf::from(objc2_foundation::NSHomeDirectory().to_string()).join("Library/Application Support/Lianyin")
}

pub(super) fn prepare_media_directory() -> anyhow::Result<()> {
    let media = lianyin_share::ios_media_dir()?;
    std::fs::create_dir_all(&media)?;
    #[cfg(all(feature = "ios-fixture", debug_assertions))]
    write_synthetic_audio(&media)?;
    Ok(())
}

#[cfg(all(feature = "ios-fixture", debug_assertions))]
fn write_synthetic_audio(directory: &std::path::Path) -> anyhow::Result<()> {
    use std::io::Write;
    let path = directory.join("Lianyin-iOS-test-tone.wav");
    let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let sample_rate = 48_000_u32;
    let samples = sample_rate * 12;
    let data_size = samples * 2;
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data_size).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16_u32.to_le_bytes())?;
    file.write_all(&1_u16.to_le_bytes())?; // PCM
    file.write_all(&1_u16.to_le_bytes())?; // mono
    file.write_all(&sample_rate.to_le_bytes())?;
    file.write_all(&(sample_rate * 2).to_le_bytes())?;
    file.write_all(&2_u16.to_le_bytes())?;
    file.write_all(&16_u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_size.to_le_bytes())?;
    let mut pcm = Vec::with_capacity(data_size as usize);
    for frame in 0..samples {
        let phase = frame as f64 * 440.0 * std::f64::consts::TAU / f64::from(sample_rate);
        let fade = (f64::from(frame.min(samples - 1 - frame)) / 480.0).min(1.0);
        let sample = (phase.sin() * fade * 0.08 * f64::from(i16::MAX)) as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    file.write_all(&pcm)?;
    Ok(())
}
