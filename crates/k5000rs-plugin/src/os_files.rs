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

use k5000_rs::rom_builder::{build_cc0_rom, BuiltRomSet, NUM_PCM_WAVES};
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
    pub enable_fx: bool,
    pub bg_animation: bool,
}

impl Default for PluginSettings {
    fn default() -> Self {
        Self {
            firmware_path: None,
            rom_mode: RomMode::Cc0Default,
            external_boot_rom: None,
            external_pcm_rom: None,
            custom_wav_slots: BTreeMap::new(),
            enable_fx: true,
            bg_animation: true,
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

/// Resolved Boot ROM + PCM ROM binary pair ready to load into `K5000Bus`.
pub struct LoadedRomPair {
    pub boot_rom: Vec<u8>,
    pub pcm_rom: Vec<u8>,
    pub mode: RomMode,
    pub custom_count: usize,
    pub total_samples: usize,
    pub status_label: String,
}

/// Build or load the active ROM pair according to `settings.rom_mode`.
/// Defaults to our built-in CC0 1.0 ROM compiled natively from `firmware` (~132 ms).
pub fn resolve_roms(firmware: &[u8], settings: &PluginSettings) -> LoadedRomPair {
    match settings.rom_mode {
        RomMode::ExternalDump => {
            if let (Some(bp), Some(pp)) = (&settings.external_boot_rom, &settings.external_pcm_rom) {
                if let (Ok(boot), Ok(pcm)) = (fs::read(bp), fs::read(pp)) {
                    if boot.len() >= BOOT_ROM_SIZE && pcm.len() >= 1024 {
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
                        };
                    }
                }
            }
            // Fallback gracefully to CC0 Default if external files are missing
            build_and_wrap_cc0(firmware, None, RomMode::Cc0Default)
        }
        RomMode::CustomBuilt => {
            // Materialize custom WAV slot links/copies into a staging folder for `build_cc0_rom`
            let stage = custom_wavs_dir();
            let _ = fs::create_dir_all(&stage);
            // Clean previous staged links/files
            if let Ok(rd) = fs::read_dir(&stage) {
                for ent in rd.flatten() {
                    let _ = fs::remove_file(ent.path());
                }
            }
            let mut copied = 0usize;
            for (&slot, wav_path) in &settings.custom_wav_slots {
                if slot < NUM_PCM_WAVES && wav_path.exists() {
                    let dst = stage.join(format!("{slot:03}.wav"));
                    if fs::copy(wav_path, &dst).is_ok() {
                        copied += 1;
                    }
                }
            }
            let built = build_cc0_rom(firmware, if copied > 0 { Some(stage.as_path()) } else { None });
            let _ = fs::write(built_boot_rom_path(), &built.boot_rom);
            let _ = fs::write(built_pcm_rom_path(), &built.pcm_rom);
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
            }
        }
        RomMode::Cc0Default => build_and_wrap_cc0(firmware, None, RomMode::Cc0Default),
    }
}

fn build_and_wrap_cc0(firmware: &[u8], custom_dir: Option<&Path>, mode: RomMode) -> LoadedRomPair {
    let built: BuiltRomSet = build_cc0_rom(firmware, custom_dir);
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

/// Read a small downsampled waveform preview (`n_bins` min/max pairs in -1..1) from a 16-bit WAV file.
pub fn wav_preview_peaks(path: &Path, n_bins: usize) -> Option<Vec<(f32, f32)>> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut channels = 1usize;
    let mut bits = 16u16;
    let mut pos = 12usize;
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let sz = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let bs = pos + 8;
        let be = (bs + sz).min(bytes.len());
        if id == b"fmt " && sz >= 16 {
            channels = u16::from_le_bytes([bytes[bs + 2], bytes[bs + 3]]).max(1) as usize;
            bits = u16::from_le_bytes([bytes[bs + 14], bytes[bs + 15]]);
        } else if id == b"data" {
            data = Some(&bytes[bs..be]);
            break;
        }
        pos = be + (sz & 1);
    }
    if bits != 16 {
        return None;
    }
    let raw = data?;
    let frame_bytes = channels * 2;
    let frames = raw.len() / frame_bytes;
    if frames == 0 || n_bins == 0 {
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
            let off = f * frame_bytes;
            let s = i16::from_le_bytes([raw[off], raw[off + 1]]) as f32 / 32768.0;
            lo = lo.min(s);
            hi = hi.max(s);
            f += step;
        }
        peaks.push((lo, hi));
    }
    Some(peaks)
}
