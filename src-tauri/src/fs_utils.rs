use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

pub fn get_free_disk_bytes(path: &Path) -> u64 {
    // Walk up until an existing directory or drive root is found
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if let Some(p) = probe.parent() {
            if p == probe {
                break;
            }
            probe = p.to_path_buf();
        } else {
            break;
        }
    }
    let wide: Vec<u16> = probe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 {
        avail
    } else {
        0
    }
}

pub fn get_primary_screen_resolution() -> (u32, u32) {
    let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if w >= 800 && h >= 600 {
        (w as u32, h as u32)
    } else {
        (1920, 1080)
    }
}

pub fn is_vcredist_x64_installed() -> bool {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    for key_path in [
        r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64",
        r"SOFTWARE\WOW6432Node\Microsoft\VisualStudio\14.0\VC\Runtimes\x64",
    ] {
        if let Ok(k) = hklm.open_subkey(key_path) {
            let installed: u32 = k.get_value("Installed").unwrap_or(0);
            let major: u32 = k.get_value("Major").unwrap_or(0);
            let minor: u32 = k.get_value("Minor").unwrap_or(0);
            if installed == 1 && major >= 14 && minor >= 30 {
                return true;
            }
        }
    }
    false
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let file = File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let mut reader = BufReader::with_capacity(512 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 512 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn is_preserved_rel_path(rel_slash: &str, preserved: &[String]) -> bool {
    let low = rel_slash.replace('\\', "/").to_lowercase();
    preserved.iter().any(|p| {
        let pl = p.replace('\\', "/").to_lowercase();
        low == pl || low.starts_with(&pl)
    })
}

/// Validates an archive entry path to prevent Zip/Tar-Slip attacks.
pub fn safe_join(base: &Path, entry_path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in entry_path.components() {
        match comp {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            _ => return Err(anyhow!("Unsafe archive path: {}", entry_path.display())),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(anyhow!("Empty archive entry path"));
    }
    Ok(base.join(clean))
}

#[derive(Debug, Default)]
pub struct ExtractOutcome {
    pub files_extracted: u64,
    pub bytes_extracted: u64,
    pub deleted_list: Vec<String>,
}

/// Extracts a `.tar.zst` archive cleanly into `dest_dir`.
/// - If `skip_preserved_if_exists` is true, files matching `preserved_paths` that ALREADY exist on disk are left untouched!
/// - If the archive contains `__kamen_deleted__.json`, returns the list of paths to delete cleanly.
pub fn extract_tar_zst<F>(
    archive_path: &Path,
    dest_dir: &Path,
    preserved_paths: &[String],
    skip_preserved_if_exists: bool,
    cancel: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<ExtractOutcome>
where
    F: FnMut(u64, u64, &str),
{
    let file = File::open(archive_path)
        .with_context(|| format!("Cannot open archive {}", archive_path.display()))?;
    let buf_reader = BufReader::with_capacity(1024 * 1024, file);
    let decoder = zstd::stream::read::Decoder::new(buf_reader)?;
    let mut archive = tar::Archive::new(decoder);

    let mut outcome = ExtractOutcome::default();
    for entry_res in archive.entries()? {
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("Операция отменена пользователем"));
        }
        let mut entry = entry_res?;
        let rel_path = entry.path()?.into_owned();
        let rel_str = rel_path.to_string_lossy().replace('\\', "/");

        if rel_str == "__kamen_deleted__.json" {
            let mut txt = String::new();
            entry.read_to_string(&mut txt)?;
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                if let Some(arr) = v.get("deleted").and_then(|d| d.as_array()) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            outcome.deleted_list.push(s.to_string());
                        }
                    }
                }
            }
            continue;
        }

        let target = safe_join(dest_dir, &rel_path)?;

        if skip_preserved_if_exists
            && target.exists()
            && is_preserved_rel_path(&rel_str, preserved_paths)
        {
            continue;
        }

        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }

        let sz = entry.size();
        // Overwrite cleanly (remove read-only attribute if present)
        if target.exists() {
            if let Ok(meta) = fs::metadata(&target) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&target, perms);
                }
            }
        }
        entry.unpack(&target)
            .with_context(|| format!("Failed extracting {}", rel_str))?;

        outcome.files_extracted += 1;
        outcome.bytes_extracted += sz;
        if outcome.files_extracted % 60 == 0 || sz > 8 * 1024 * 1024 {
            on_progress(outcome.files_extracted, outcome.bytes_extracted, &rel_str);
        }
    }

    Ok(outcome)
}
