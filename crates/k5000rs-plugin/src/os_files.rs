//! User OS (`STMATE.SYS` / `k5kw403.zip`) and K5000W PCM ROM storage & builder manager.
//!
//! No copyrighted Kawai firmware is ever distributed with `k5000rs`.
//! - Users supply their own `STMATE.SYS` (or `k5kw403.zip`, auto-extracted).
//! - Our **CC0 1.0 Public Domain PCM ROM** (`k5000_rs::rom_builder`) is compiled automatically
//!   by default (~132 ms) so all 64/64 patches play immediately.
//! - Users can also build custom ROMs from their own `.wav` samples per slot (`0..463`) or
//!   load physical hardware `boot_rom.bin` + `pcm_rom.bin` dumps via the `ROM` tab.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use k5000_rs::rom_builder::{
    build_cc0_rom_with_slots, decode_wav_to_mono_44k, BuiltRomSet, NUM_PCM_WAVES,
};
use serde::{Deserialize, Serialize};

pub const FIRMWARE_SIZE: usize = 0x10_0000; // 1 MiB STMATE.SYS
pub const BOOT_ROM_SIZE: usize = 0x04_0000; // 256 KiB

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RomMode {
    /// Built-in CC0 1.0 procedural K5000W PCM ROM (default!)
    #[default]
    Cc0Default,
    /// Built from our CC0 base + user-assigned custom `.wav` files in `custom_wavs/`
    CustomBuilt,
    /// User-supplied external / physical hardware `boot_rom.bin` + `pcm_rom.bin`
    ExternalDump,
}

impl RomMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cc0Default => "CC0 DEFAULT",
            Self::CustomBuilt => "CUSTOM WAV ROM",
            Self::ExternalDump => "EXTERNAL DUMP",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSettings {
    pub firmware_path: Option<PathBuf>,
    pub rom_mode: RomMode,
    pub external_boot_rom: Option<PathBuf>,
    pub external_pcm_rom: Option<PathBuf>,
    pub custom_wav_slots: BTreeMap<usize, PathBuf>,
    /// Optional per-slot loop override (`true` = looped, `false` = one-shot).
    #[serde(default)]
    pub custom_wav_loops: BTreeMap<usize, bool>,
    pub enable_fx: bool,
    pub bg_animation: bool,
    /// How opaque the 3D background is (`0.0..=1.0`).
    #[serde(default = "default_bg_opacity")]
    pub bg_opacity: f32,
}

const fn default_bg_opacity() -> f32 {
    crate::bg3d::DEFAULT_OPACITY
}

impl Default for PluginSettings {
    fn default() -> Self {
        Self {
            firmware_path: None,
            rom_mode: RomMode::Cc0Default,
            external_boot_rom: None,
            external_pcm_rom: None,
            custom_wav_slots: BTreeMap::new(),
            custom_wav_loops: BTreeMap::new(),
            enable_fx: true,
            bg_animation: true,
            bg_opacity: default_bg_opacity(),
        }
    }
}

/// Standard per-user data directory (`~/Library/Application Support/k5000rs` on macOS,
/// `~/.local/share/k5000rs` on Linux, `%APPDATA%\k5000rs` on Windows).
pub fn data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Library/Application Support/k5000rs");
    }
    #[cfg(target_os = "windows")]
    if let Some(app) = std::env::var_os("APPDATA") {
        return PathBuf::from(app).join("k5000rs");
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join("k5000rs");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/share/k5000rs");
    }
    PathBuf::from("k5000rs_data")
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn custom_wavs_dir() -> PathBuf {
    data_dir().join("custom_wavs")
}

pub fn stored_firmware_path() -> PathBuf {
    data_dir().join("STMATE.SYS")
}

pub fn built_boot_rom_path() -> PathBuf {
    data_dir().join("built_boot_rom.bin")
}

pub fn built_pcm_rom_path() -> PathBuf {
    data_dir().join("built_pcm_rom.bin")
}

pub fn load_settings() -> PluginSettings {
    let path = settings_path();
    if let Ok(text) = fs::read_to_string(&path) {
        if let Ok(s) = serde_json::from_str::<PluginSettings>(&text) {
            return s;
        }
    }
    PluginSettings::default()
}

pub fn save_settings(settings: &PluginSettings) {
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = fs::write(settings_path(), json);
    }
}

/// Extract `STMATE.SYS` (1 MiB) from either a raw `.SYS` file or a Kawai `.zip` update archive (`k5kw403.zip`).
pub fn read_firmware_from_path(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    if bytes.len() == FIRMWARE_SIZE {
        return Ok(bytes);
    }
    // Check ZIP magic ("PK\x03\x04")
    if bytes.len() > 4 && &bytes[0..4] == b"PK\x03\x04" {
        let cursor = std::io::Cursor::new(bytes);
        let mut archive =
            zip::ZipArchive::new(cursor).map_err(|e| format!("Invalid ZIP archive: {e}"))?;
        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| format!("ZIP entry error: {e}"))?;
            let name = file.name().to_ascii_uppercase();
            if name.ends_with("STMATE.SYS") || file.size() as usize == FIRMWARE_SIZE {
                let mut out = Vec::with_capacity(FIRMWARE_SIZE);
                file.read_to_end(&mut out)
                    .map_err(|e| format!("Failed to extract STMATE.SYS: {e}"))?;
                if out.len() == FIRMWARE_SIZE {
                    return Ok(out);
                }
            }
        }
        return Err("ZIP archive does not contain a 1 MiB STMATE.SYS firmware image".into());
    }
    Err(format!(
        "Expected 1,048,576-byte STMATE.SYS (or k5kw403.zip), got {} bytes",
        bytes.len()
    ))
}

/// Import a user-selected `STMATE.SYS` or `k5kw403.zip` into the plugin's data folder.
pub fn import_firmware_file(src: &Path) -> Result<PathBuf, String> {
    let fw = read_firmware_from_path(src)?;
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create data dir: {e}"))?;
    let dst = stored_firmware_path();
    fs::write(&dst, &fw).map_err(|e| format!("Failed to save STMATE.SYS: {e}"))?;
    Ok(dst)
}

/// Locate a valid `STMATE.SYS` from settings, env var (`K5000_FW_PATH`), data dir, or local `roms/`.
pub fn locate_firmware(settings: &PluginSettings) -> Option<(PathBuf, Vec<u8>)> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = &settings.firmware_path {
        candidates.push(p.clone());
    }
    if let Ok(env_p) = std::env::var("K5000_FW_PATH") {
        candidates.push(PathBuf::from(env_p));
    }
    candidates.push(stored_firmware_path());
    candidates.push(PathBuf::from("roms/STMATE.SYS"));
    candidates.push(PathBuf::from("k5kw403.zip"));

    for p in candidates {
        if p.exists() {
            if let Ok(fw) = read_firmware_from_path(&p) {
                return Some((p, fw));
            }
        }
    }
    None
}

/// Validate & copy a user-picked WAV file safely into `custom_wavs/` so moving or deleting the
/// original file later never breaks ROM rebuilds, and picking a file already inside `custom_wavs/`
/// never deletes itself.
pub fn import_custom_wav(slot: usize, src: &Path) -> Result<(PathBuf, String), String> {
    if slot >= NUM_PCM_WAVES {
        return Err(format!("Invalid wave slot {slot}"));
    }
    let bytes = fs::read(src).map_err(|e| format!("Failed to read WAV: {e}"))?;
    let decoded = decode_wav_to_mono_44k(&bytes)?;

    let dir = custom_wavs_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create custom_wavs dir: {e}"))?;
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wave")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(28)
        .collect::<String>();
    let dst = dir.join(format!("{slot:03}_{stem}.wav"));
    let same_file = src
        .canonicalize()
        .ok()
        .zip(dst.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    if !same_file {
        fs::write(&dst, &bytes).map_err(|e| format!("Failed to store WAV copy: {e}"))?;
    }

    let mut info = format!(
        "{} HZ · {}-BIT{}",
        decoded.orig_sample_rate,
        decoded.orig_bits,
        if decoded.orig_sample_rate != 44_100 {
            " → 44.1 KHZ"
        } else {
            ""
        }
    );
    if decoded.smpl_has_loop {
        info.push_str(" · SMPL LOOP");
    }
    if decoded.truncated {
        info.push_str(" · TRUNCATED TO 1.48S");
    }
    Ok((dst, info))
}

/// Resolved Boot ROM + PCM ROM binary pair ready to load into `K5000Bus`.
pub struct LoadedRomPair {
    pub boot_rom: Vec<u8>,
    pub pcm_rom: Vec<u8>,
    pub mode: RomMode,
    pub custom_count: usize,
    pub total_samples: usize,
    pub status_label: String,
    pub warning: Option<String>,
}

/// Build or load the active ROM pair according to `settings.rom_mode`.
/// Defaults to our built-in CC0 1.0 ROM compiled natively from `firmware` (~132 ms).
pub fn resolve_roms(firmware: &[u8], settings: &PluginSettings) -> LoadedRomPair {
    match settings.rom_mode {
        RomMode::ExternalDump => {
            let err_msg = match (&settings.external_boot_rom, &settings.external_pcm_rom) {
                (Some(bp), Some(pp)) => match (fs::read(bp), fs::read(pp)) {
                    (Ok(boot), Ok(pcm)) => {
                        if boot.len() < BOOT_ROM_SIZE {
                            format!(
                                "External boot ROM too small ({} bytes, need >= 262,144) — fell back to CC0",
                                boot.len()
                            )
                        } else if pcm.len() < 1024 {
                            format!(
                                "External PCM ROM too small ({} bytes) — fell back to CC0",
                                pcm.len()
                            )
                        } else {
                            let total_samples = pcm.len() / 2;
                            return LoadedRomPair {
                                boot_rom: boot,
                                pcm_rom: pcm,
                                mode: RomMode::ExternalDump,
                                custom_count: 0,
                                total_samples,
                                status_label: format!(
                                    "EXTERNAL ROM ({:.1} MB PCM)",
                                    total_samples as f64 * 2.0 / 1_048_576.0
                                ),
                                warning: None,
                            };
                        }
                    }
                    (Err(e), _) => {
                        format!("Cannot read external boot ROM ({e}) — fell back to CC0")
                    }
                    (_, Err(e)) => format!("Cannot read external PCM ROM ({e}) — fell back to CC0"),
                },
                (None, _) => "External boot ROM path not set — using CC0 default".into(),
                (_, None) => "External PCM ROM path not set — using CC0 default".into(),
            };
            let mut fallback = build_and_wrap_cc0(firmware, RomMode::Cc0Default);
            fallback.status_label = format!("CC0 FALLBACK ({})", err_msg);
            fallback.warning = Some(err_msg);
            fallback
        }
        RomMode::CustomBuilt => {
            let built = build_cc0_rom_with_slots(
                firmware,
                &settings.custom_wav_slots,
                &settings.custom_wav_loops,
            );
            let warning = if built.warnings.is_empty() {
                None
            } else {
                Some(built.warnings.join(" · "))
            };
            LoadedRomPair {
                boot_rom: built.boot_rom,
                pcm_rom: built.pcm_rom,
                mode: RomMode::CustomBuilt,
                custom_count: built.custom_wav_count,
                total_samples: built.total_samples,
                status_label: format!(
                    "CUSTOM ROM ({} WAVs + CC0, {:.1} MB)",
                    built.custom_wav_count,
                    built.total_samples as f64 * 2.0 / 1_048_576.0
                ),
                warning,
            }
        }
        RomMode::Cc0Default => build_and_wrap_cc0(firmware, RomMode::Cc0Default),
    }
}

fn build_and_wrap_cc0(firmware: &[u8], mode: RomMode) -> LoadedRomPair {
    let empty_slots = BTreeMap::new();
    let empty_loops = BTreeMap::new();
    let built: BuiltRomSet = build_cc0_rom_with_slots(firmware, &empty_slots, &empty_loops);
    LoadedRomPair {
        boot_rom: built.boot_rom,
        pcm_rom: built.pcm_rom,
        mode,
        custom_count: built.custom_wav_count,
        total_samples: built.total_samples,
        status_label: format!(
            "CC0 1.0 DEFAULT ({} WAVES, {:.1} MB)",
            built.wave_count,
            built.total_samples as f64 * 2.0 / 1_048_576.0
        ),
        warning: None,
    }
}

/// Bulk-import a directory of WAV files named `<wave_id>.wav` or `<wave_id>_*.wav` (0..463).
pub fn scan_wav_folder(dir: &Path) -> BTreeMap<usize, PathBuf> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_wav = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wav"));
        if !is_wav {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            let digits: String = stem.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<usize>() {
                if id < NUM_PCM_WAVES {
                    map.insert(id, path);
                }
            }
        }
    }
    map
}

/// Read a downsampled waveform preview (`n_bins` min/max pairs in -1..1) from any supported WAV file
/// (8/16/24/32-bit PCM, 32/64-bit IEEE float, or `WAVE_FORMAT_EXTENSIBLE`, any sample rate).
pub fn wav_preview_peaks(path: &Path, n_bins: usize) -> Option<Vec<(f32, f32)>> {
    if n_bins == 0 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let decoded = decode_wav_to_mono_44k(&bytes).ok()?;
    let samples = &decoded.samples_f32;
    let frames = samples.len();
    if frames == 0 {
        return None;
    }
    let mut peaks = Vec::with_capacity(n_bins);
    for b in 0..n_bins {
        let f0 = b * frames / n_bins;
        let f1 = ((b + 1) * frames / n_bins).max(f0 + 1).min(frames);
        let mut lo = 0.0f32;
        let mut hi = 0.0f32;
        let step = ((f1 - f0) / 32).max(1);
        let mut f = f0;
        while f < f1 {
            let s = samples[f].clamp(-1.0, 1.0);
            lo = lo.min(s);
            hi = hi.max(s);
            f += step;
        }
        peaks.push((lo, hi));
    }
    Some(peaks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_before_the_opacity_keep_the_usual_look() {
        let mut old = serde_json::to_value(PluginSettings::default()).unwrap();
        assert!(old.as_object_mut().unwrap().remove("bg_opacity").is_some());
        let read: PluginSettings = serde_json::from_value(old).unwrap();
        assert_eq!(read.bg_opacity, crate::bg3d::DEFAULT_OPACITY);
    }
}
