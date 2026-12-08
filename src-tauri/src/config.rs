use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const LAUNCHER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_GITHUB_REPO: &str = "zbezhinskiyeduard-create/skyrim-kamen-modpack";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherSettings {
    pub install_dir: String,
    pub github_repo: String,
    #[serde(default)]
    pub github_token: String,
    #[serde(default)]
    pub keep_seed_archives: bool,
    #[serde(default)]
    pub custom_torrent_source: String,
    #[serde(default)]
    pub direct_peer: String,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            install_dir: default_install_dir(),
            github_repo: DEFAULT_GITHUB_REPO.to_string(),
            github_token: String::new(),
            keep_seed_archives: false,
            custom_torrent_source: String::new(),
            direct_peer: String::new(),
        }
    }
}

pub fn default_install_dir() -> String {
    // Prefer D:\Games\KamenModpack if D:\ exists, otherwise C:\Games\KamenModpack
    if Path::new("D:\\").exists() {
        "D:\\Games\\KamenModpack".to_string()
    } else {
        "C:\\Games\\KamenModpack".to_string()
    }
}

pub fn settings_path() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("KamenModpack").join("settings.json")
}

pub fn load_settings() -> LauncherSettings {
    let p = settings_path();
    if let Ok(raw) = fs::read_to_string(&p) {
        if let Ok(mut s) = serde_json::from_str::<LauncherSettings>(&raw) {
            if s.github_repo.trim().is_empty() {
                s.github_repo = DEFAULT_GITHUB_REPO.to_string();
            }
            if s.install_dir.trim().is_empty() {
                s.install_dir = default_install_dir();
            }
            return s;
        }
    }
    LauncherSettings::default()
}

pub fn save_settings(settings: &LauncherSettings) -> anyhow::Result<()> {
    let p = settings_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(settings)?;
    fs::write(p, json)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledState {
    pub version: String,
    pub installed_at: String,
}

pub fn state_file_path(install_dir: &Path) -> PathBuf {
    install_dir.join(".kamen_state.json")
}

pub fn load_installed_state(install_dir: &Path) -> Option<InstalledState> {
    let p = state_file_path(install_dir);
    let raw = fs::read_to_string(p).ok()?;
    let st: InstalledState = serde_json::from_str(&raw).ok()?;
    // Verify MO2 executable actually exists so a deleted folder doesn't look "installed"
    if install_dir.join("MO2").join("ModOrganizer.exe").is_file()
        && install_dir.join("Stock Game").join("SkyrimSE.exe").is_file()
    {
        Some(st)
    } else {
        None
    }
}

pub fn save_installed_state(install_dir: &Path, version: &str) -> anyhow::Result<()> {
    fs::create_dir_all(install_dir)?;
    let st = InstalledState {
        version: version.to_string(),
        installed_at: format!("{}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)),
    };
    fs::write(state_file_path(install_dir), serde_json::to_string_pretty(&st)?)?;
    Ok(())
}

// =============================================================================
// REMOTE METADATA (latest.json & manifest.json.zst)
// =============================================================================
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteLatest {
    pub schema_version: u32,
    pub modpack_name: String,
    pub latest_version: String,
    pub base_version: String,
    #[serde(default)]
    pub updated_at: String,
    pub launcher: Option<LauncherReleaseInfo>,
    pub base: BaseReleaseInfo,
    pub manifest_url: String,
    #[serde(default)]
    pub patches: Vec<PatchReleaseInfo>,
    #[serde(default)]
    pub changelog: Vec<ChangelogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherReleaseInfo {
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseReleaseInfo {
    pub version: String,
    #[serde(default)]
    pub folder_name: String,
    #[serde(default)]
    pub infohash: String,
    #[serde(default)]
    pub magnet: String,
    #[serde(default)]
    pub torrent_url: String,
    #[serde(default)]
    pub total_download_bytes: u64,
    #[serde(default)]
    pub total_installed_bytes: u64,
    #[serde(default)]
    pub initial_peers: Vec<String>,
    #[serde(default)]
    pub packs: Vec<BasePackInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BasePackInfo {
    pub filename: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub file_count: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchReleaseInfo {
    pub from_version: String,
    pub to_version: String,
    pub filename: String,
    pub url: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub changed_files: u64,
    pub deleted_files: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangelogEntry {
    pub version: String,
    pub date: String,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub schema_version: u32,
    pub modpack_name: String,
    pub version: String,
    #[serde(default)]
    pub total_files: u64,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub preserved_paths: Vec<String>,
    /// rel_path -> [size_bytes, sha256_hex]
    pub files: HashMap<String, (u64, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProgressEvent {
    pub phase: String, // "idle" | "torrent" | "extract" | "patch" | "verify" | "vcredist" | "self_update" | "done" | "error"
    pub title: String,
    pub detail: String,
    pub percent: Option<f64>,
    pub speed_bps: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub peers: usize,
    pub active: bool,
}

pub fn version_gt(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u32> {
        s.trim_start_matches('v')
            .split('.')
            .map(|p| p.parse::<u32>().unwrap_or(0))
            .collect()
    };
    let va = parse(a);
    let vb = parse(b);
    let n = va.len().max(vb.len());
    for i in 0..n {
        let xa = *va.get(i).unwrap_or(&0);
        let xb = *vb.get(i).unwrap_or(&0);
        if xa != xb {
            return xa > xb;
        }
    }
    false
}
