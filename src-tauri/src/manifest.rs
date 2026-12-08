use crate::config::{ProgressEvent, ReleaseManifest};
use crate::fs_utils::{is_preserved_rel_path, sha256_file};
use anyhow::{anyhow, Context, Result};
use rayon::prelude::*;
use serde::Serialize;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize)]
pub struct VerifyReport {
    pub total_checked: u64,
    pub missing_count: usize,
    pub corrupted_count: usize,
    pub sample_issues: Vec<String>,
}

pub fn load_manifest_zst_bytes(data: &[u8]) -> Result<ReleaseManifest> {
    let decoded = zstd::stream::decode_all(data).context("Failed to decompress manifest.json.zst")?;
    let man: ReleaseManifest =
        serde_json::from_slice(&decoded).context("Failed to parse manifest JSON")?;
    Ok(man)
}

pub fn load_local_manifest(install_dir: &Path) -> Result<ReleaseManifest> {
    let candidates = [
        install_dir.join(".cache").join("manifest.json.zst"),
        install_dir.join(".cache").join("base").join("manifest.json.zst"),
    ];
    for p in candidates {
        if p.is_file() {
            let bytes = fs::read(&p)?;
            return load_manifest_zst_bytes(&bytes);
        }
    }
    Err(anyhow!("Локальный manifest.json.zst не найден"))
}

pub fn verify_installation<F>(
    install_dir: &Path,
    manifest: &ReleaseManifest,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<VerifyReport>
where
    F: Fn(ProgressEvent) + Send + Sync,
{
    let items: Vec<(&String, &(u64, String))> = manifest
        .files
        .iter()
        .filter(|(rel, _)| !is_preserved_rel_path(rel, &manifest.preserved_paths))
        .collect();

    let total_files = items.len() as u64;
    let total_bytes: u64 = items.iter().map(|(_, (sz, _))| *sz).sum();

    let done_files = AtomicU64::new(0);
    let done_bytes = AtomicU64::new(0);
    let missing = Mutex::new(Vec::<String>::new());
    let corrupted = Mutex::new(Vec::<String>::new());

    items.par_iter().for_each(|(rel, (expected_sz, expected_sha))| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let fp = install_dir.join(rel.replace('/', "\\"));
        if !fp.is_file() {
            if let Ok(mut m) = missing.lock() {
                m.push((*rel).clone());
            }
        } else {
            let ok = match fs::metadata(&fp) {
                Ok(meta) if meta.len() == *expected_sz => match sha256_file(&fp) {
                    Ok(h) => h.eq_ignore_ascii_case(expected_sha),
                    Err(_) => false,
                },
                _ => false,
            };
            if !ok {
                if let Ok(mut c) = corrupted.lock() {
                    c.push((*rel).clone());
                }
            }
        }

        let df = done_files.fetch_add(1, Ordering::Relaxed) + 1;
        let db = done_bytes.fetch_add(*expected_sz, Ordering::Relaxed) + *expected_sz;
        if df % 350 == 0 || df == total_files {
            let pct = if total_bytes > 0 {
                (db as f64 * 100.0) / (total_bytes as f64)
            } else {
                100.0
            };
            on_progress(ProgressEvent {
                phase: "verify".into(),
                title: "Проверка целостности файлов".into(),
                detail: format!("Проверено {} из {} файлов", df, total_files),
                percent: Some(pct.min(100.0)),
                speed_bps: 0,
                downloaded_bytes: db,
                total_bytes,
                peers: 0,
                active: true,
            });
        }
    });

    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("Проверка отменена"));
    }

    let miss_vec = missing.into_inner().unwrap_or_default();
    let corr_vec = corrupted.into_inner().unwrap_or_default();
    let mut sample_issues = Vec::new();
    for p in miss_vec.iter().take(12) {
        sample_issues.push(format!("Отсутствует: {}", p));
    }
    for p in corr_vec.iter().take(12) {
        sample_issues.push(format!("Повреждён: {}", p));
    }

    Ok(VerifyReport {
        total_checked: total_files,
        missing_count: miss_vec.len(),
        corrupted_count: corr_vec.len(),
        sample_issues,
    })
}
