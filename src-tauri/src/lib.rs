mod config;
mod fs_utils;
mod manifest;
mod setup;
mod torrent;
mod updater;

use config::{
    load_installed_state, load_settings, save_installed_state, save_settings, version_gt,
    LauncherSettings, ProgressEvent, RemoteLatest, LAUNCHER_VERSION,
};
use fs_utils::{
    extract_tar_zst, get_free_disk_bytes, get_primary_screen_resolution, is_vcredist_x64_installed,
};
use manifest::{load_local_manifest, verify_installation, VerifyReport};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};
use torrent::SeedingSession;

pub struct AppState {
    pub settings: Mutex<LauncherSettings>,
    pub remote_latest: Mutex<Option<RemoteLatest>>,
    pub remote_state: Mutex<String>, // "checking" | "ok" | "no_release" | "private_or_missing" | "offline"
    pub remote_message: Mutex<Option<String>>,
    pub busy: AtomicBool,
    pub cancel: Arc<AtomicBool>,
    pub seeding: tokio::sync::Mutex<Option<SeedingSession>>,
}

impl AppState {
    fn new() -> Self {
        Self {
            settings: Mutex::new(load_settings()),
            remote_latest: Mutex::new(None),
            remote_state: Mutex::new("checking".to_string()),
            remote_message: Mutex::new(None),
            busy: AtomicBool::new(false),
            cancel: Arc::new(AtomicBool::new(false)),
            seeding: tokio::sync::Mutex::new(None),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LauncherStatus {
    pub launcher_version: String,
    pub install_dir: String,
    pub github_repo: String,
    pub github_token_set: bool,
    pub keep_seed_archives: bool,
    pub custom_torrent_source: String,
    pub direct_peer: String,
    pub is_installed: bool,
    pub installed_version: Option<String>,
    pub free_disk_bytes: u64,
    pub vcredist_ok: bool,
    pub screen_width: u32,
    pub screen_height: u32,
    pub is_seeding: bool,
    pub has_seed_cache: bool,
    pub busy: bool,
    pub remote_latest: Option<RemoteLatest>,
    pub remote_state: String,
    pub remote_error: Option<String>,
    pub update_available: bool,
    pub launcher_update_available: bool,
    pub pending_patch_bytes: u64,
    pub pending_patch_count: usize,
}

fn find_pack_archives(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let collect = |dir: &Path, out: &mut Vec<PathBuf>| {
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_file() {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        if name.ends_with(".tar.zst") && !name.starts_with("patch_") {
                            out.push(p);
                        }
                    }
                }
            }
        }
    };
    collect(root, &mut found);
    // Also inspect 1 subdirectory deep (multi-file torrent folder e.g. KamenModpack_v1.0.0/)
    if found.is_empty() {
        if let Ok(rd) = fs::read_dir(root) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect(&p, &mut found);
                }
            }
        }
    }
    found.sort();
    found
}

fn find_manifest_in_dir(root: &Path) -> Option<PathBuf> {
    let direct = root.join("manifest.json.zst");
    if direct.is_file() {
        return Some(direct);
    }
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.flatten() {
            let p = entry.path().join("manifest.json.zst");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

async fn build_status(state: &AppState, remote_err_override: Option<String>) -> LauncherStatus {
    let settings = state.settings.lock().unwrap().clone();
    let remote = state.remote_latest.lock().unwrap().clone();
    let remote_state = state.remote_state.lock().unwrap().clone();
    let remote_err = remote_err_override.or_else(|| state.remote_message.lock().unwrap().clone());
    let install_path = PathBuf::from(&settings.install_dir);
    let inst_state = load_installed_state(&install_path);
    let installed_version = inst_state.as_ref().map(|s| s.version.clone());
    let (sw, sh) = get_primary_screen_resolution();
    let free_disk_bytes = get_free_disk_bytes(&install_path);
    let vcredist_ok = is_vcredist_x64_installed();
    let is_seeding = state.seeding.lock().await.is_some();
    let has_seed_cache = !find_pack_archives(&install_path.join(".cache").join("base")).is_empty();

    let mut update_available = false;
    let mut launcher_update_available = false;
    let mut pending_patch_bytes = 0u64;
    let mut pending_patch_count = 0usize;

    if let Some(ref rl) = remote {
        if let Some(ref linfo) = rl.launcher {
            if version_gt(&linfo.version, LAUNCHER_VERSION) {
                launcher_update_available = true;
            }
        }
        if let Some(ref cur_v) = installed_version {
            if version_gt(&rl.latest_version, cur_v) {
                let chain = updater::resolve_patch_chain(cur_v, rl);
                if !chain.is_empty() {
                    update_available = true;
                    pending_patch_count = chain.len();
                    pending_patch_bytes = chain.iter().map(|p| p.compressed_size).sum();
                }
            }
        }
    }

    LauncherStatus {
        launcher_version: LAUNCHER_VERSION.to_string(),
        install_dir: settings.install_dir,
        github_repo: settings.github_repo,
        github_token_set: !settings.github_token.trim().is_empty(),
        keep_seed_archives: settings.keep_seed_archives,
        custom_torrent_source: settings.custom_torrent_source,
        direct_peer: settings.direct_peer,
        is_installed: inst_state.is_some(),
        installed_version,
        free_disk_bytes,
        vcredist_ok,
        screen_width: sw,
        screen_height: sh,
        is_seeding,
        has_seed_cache,
        busy: state.busy.load(Ordering::Relaxed),
        remote_latest: remote,
        remote_state,
        remote_error: remote_err,
        update_available,
        launcher_update_available,
        pending_patch_bytes,
        pending_patch_count,
    }
}

fn emit_progress(app: &AppHandle, ev: ProgressEvent) {
    let _ = app.emit("launcher-progress", ev);
}

#[tauri::command]
async fn get_launcher_status(state: State<'_, AppState>) -> Result<LauncherStatus, String> {
    Ok(build_status(&state, None).await)
}

#[tauri::command]
async fn check_remote_updates(state: State<'_, AppState>) -> Result<LauncherStatus, String> {
    let settings = state.settings.lock().unwrap().clone();
    match updater::fetch_remote_latest_classified(&settings).await {
        updater::RemoteFetchOutcome::Ok(latest) => {
            *state.remote_latest.lock().unwrap() = Some(latest);
            *state.remote_state.lock().unwrap() = "ok".to_string();
            *state.remote_message.lock().unwrap() = None;
        }
        updater::RemoteFetchOutcome::NoReleaseYet(msg) => {
            *state.remote_latest.lock().unwrap() = None;
            *state.remote_state.lock().unwrap() = "no_release".to_string();
            *state.remote_message.lock().unwrap() = Some(msg);
        }
        updater::RemoteFetchOutcome::PrivateOrMissing(msg) => {
            *state.remote_latest.lock().unwrap() = None;
            *state.remote_state.lock().unwrap() = "private_or_missing".to_string();
            *state.remote_message.lock().unwrap() = Some(msg);
        }
        updater::RemoteFetchOutcome::Offline(msg) => {
            *state.remote_latest.lock().unwrap() = None;
            *state.remote_state.lock().unwrap() = "offline".to_string();
            *state.remote_message.lock().unwrap() = Some(msg);
        }
    }
    Ok(build_status(&state, None).await)
}

#[tauri::command]
async fn pick_install_dir(state: State<'_, AppState>) -> Result<LauncherStatus, String> {
    let cur = state.settings.lock().unwrap().install_dir.clone();
    let picked = tokio::task::spawn_blocking(move || {
        let mut dlg = rfd::FileDialog::new().set_title("Выберите папку установки Kamen Modpack");
        if Path::new(&cur).exists() {
            dlg = dlg.set_directory(&cur);
        }
        dlg.pick_folder()
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(folder) = picked {
        let mut s = state.settings.lock().unwrap();
        s.install_dir = folder.to_string_lossy().to_string();
        let _ = save_settings(&s);
    }
    Ok(build_status(&state, None).await)
}

#[tauri::command]
async fn pick_local_base_folder() -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Выберите папку со скачанными архивами базы (.tar.zst)")
            .pick_folder()
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(picked.map(|p| p.to_string_lossy().to_string()))
}

#[tauri::command]
async fn pick_torrent_file() -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Выберите .torrent файл базы Kamen Modpack")
            .add_filter("Torrent", &["torrent"])
            .pick_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(picked.map(|p| p.to_string_lossy().to_string()))
}

#[tauri::command]
async fn save_launcher_settings(
    state: State<'_, AppState>,
    install_dir: String,
    github_repo: String,
    github_token: Option<String>,
    keep_seed_archives: bool,
    custom_torrent_source: String,
    direct_peer: Option<String>,
) -> Result<LauncherStatus, String> {
    {
        let mut s = state.settings.lock().unwrap();
        if !install_dir.trim().is_empty() {
            s.install_dir = install_dir.trim().to_string();
        }
        if !github_repo.trim().is_empty() {
            s.github_repo = github_repo.trim().to_string();
        }
        if let Some(tok) = github_token {
            // Only overwrite if user explicitly sent a new value (empty string clears token)
            s.github_token = tok.trim().to_string();
        }
        s.keep_seed_archives = keep_seed_archives;
        s.custom_torrent_source = custom_torrent_source.trim().to_string();
        if let Some(dp) = direct_peer {
            s.direct_peer = dp.trim().to_string();
        }
        save_settings(&s).map_err(|e| e.to_string())?;
    }
    Ok(build_status(&state, None).await)
}

#[tauri::command]
fn cancel_active_task(state: State<'_, AppState>) {
    state.cancel.store(true, Ordering::Relaxed);
}

#[tauri::command]
async fn install_vcredist(app: AppHandle, state: State<'_, AppState>) -> Result<LauncherStatus, String> {
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("Уже выполняется другая операция".into());
    }
    state.cancel.store(false, Ordering::Relaxed);

    let cancel = state.cancel.clone();
    let app_cb = app.clone();
    let res: anyhow::Result<()> = async {
        let client = updater::build_http_client()?;
        let dst = std::env::temp_dir().join("vc_redist.x64.exe");
        updater::download_file_with_progress(
            &client,
            "",
            "",
            "vc_redist.x64.exe",
            "https://aka.ms/vs/17/release/vc_redist.x64.exe",
            &dst,
            "vcredist",
            "Загрузка Visual C++ 2015–2022 (x64)",
            &cancel,
            move |ev| emit_progress(&app_cb, ev),
        )
        .await?;

        emit_progress(
            &app,
            ProgressEvent {
                phase: "vcredist".into(),
                title: "Установка Visual C++ Redistributable...".into(),
                detail: "Подтвердите запрос Windows (UAC), если появится".into(),
                percent: None,
                speed_bps: 0,
                downloaded_bytes: 0,
                total_bytes: 0,
                peers: 0,
                active: true,
            },
        );

        let status = tokio::task::spawn_blocking(move || {
            std::process::Command::new(&dst)
                .args(["/install", "/passive", "/norestart"])
                .status()
        })
        .await??;

        if !status.success() && status.code() != Some(3010) {
            return Err(anyhow::anyhow!(
                "Установщик VC++ завершился с кодом {:?}",
                status.code()
            ));
        }
        Ok(())
    }
    .await;

    state.busy.store(false, Ordering::SeqCst);
    emit_progress(
        &app,
        ProgressEvent {
            phase: if res.is_ok() { "done" } else { "error" }.into(),
            title: if res.is_ok() {
                "Visual C++ установлен".into()
            } else {
                "Ошибка установки VC++".into()
            },
            detail: res.as_ref().err().map(|e| e.to_string()).unwrap_or_default(),
            percent: Some(100.0),
            speed_bps: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            peers: 0,
            active: false,
        },
    );
    res.map_err(|e| e.to_string())?;
    Ok(build_status(&state, None).await)
}

#[tauri::command]
async fn start_install_base(
    app: AppHandle,
    state: State<'_, AppState>,
    source_mode: String, // "torrent" | "local"
    local_folder: Option<String>,
    torrent_override: Option<String>,
) -> Result<LauncherStatus, String> {
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("Уже выполняется другая операция".into());
    }
    state.cancel.store(false, Ordering::Relaxed);

    let settings = state.settings.lock().unwrap().clone();
    let remote = state.remote_latest.lock().unwrap().clone();
    let install_dir = PathBuf::from(&settings.install_dir);
    let cancel = state.cancel.clone();

    let res: anyhow::Result<()> = async {
        fs::create_dir_all(&install_dir)?;

        // Check free disk space (~105 GB required for safe unpack; ~165 GB if keeping seed archives)
        let needed_gb: u64 = if source_mode == "torrent" && settings.keep_seed_archives {
            165
        } else {
            105
        };
        let free_bytes = get_free_disk_bytes(&install_dir);
        if free_bytes > 0 && free_bytes < needed_gb * 1024 * 1024 * 1024 {
            return Err(anyhow::anyhow!(
                "Недостаточно свободного места на диске: доступно {:.1} ГБ, требуется минимум {} ГБ.",
                free_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                needed_gb
            ));
        }

        let pack_root: PathBuf = if source_mode == "local" {
            let folder = local_folder
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("Не выбрана локальная папка с архивами базы"))?;
            PathBuf::from(folder)
        } else {
            // Resolve torrent source: override -> custom setting -> remote latest.json
            let cache_base = install_dir.join(".cache").join("base");
            let mut torrent_bytes: Option<Vec<u8>> = None;
            let mut source_str = torrent_override
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    if !settings.custom_torrent_source.trim().is_empty() {
                        Some(settings.custom_torrent_source.clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_default();

            if source_str.is_empty() {
                if let Some(ref rl) = remote {
                    if !rl.base.torrent_url.is_empty() {
                        let client = updater::build_http_client()?;
                        let fname = rl
                            .base
                            .torrent_url
                            .rsplit('/')
                            .next()
                            .unwrap_or("KamenModpack.torrent");
                        if let Ok(tb) = updater::fetch_asset_bytes(
                            &client,
                            &settings.github_repo,
                            &settings.github_token,
                            fname,
                            &rl.base.torrent_url,
                        )
                        .await
                        {
                            // Save .torrent locally so user can also seed later!
                            let _ = fs::create_dir_all(install_dir.join(".cache"));
                            let _ = fs::write(install_dir.join(".cache").join("base.torrent"), &tb);
                            torrent_bytes = Some(tb);
                        }
                    }
                    if torrent_bytes.is_none() && !rl.base.magnet.is_empty() {
                        source_str = rl.base.magnet.clone();
                    }
                }
            } else if Path::new(&source_str).is_file() {
                if let Ok(tb) = fs::read(&source_str) {
                    let _ = fs::create_dir_all(install_dir.join(".cache"));
                    let _ = fs::write(install_dir.join(".cache").join("base.torrent"), &tb);
                }
            }

            if torrent_bytes.is_none() && source_str.is_empty() {
                return Err(anyhow::anyhow!(
                    "Нет источника торрента. Опубликуйте релиз v1.0.0 на GitHub или укажите .torrent / magnet в настройках."
                ));
            }

            let mut direct_peers = Vec::new();
            if !settings.direct_peer.trim().is_empty() {
                direct_peers.push(settings.direct_peer.trim().to_string());
            }
            if let Some(ref rl) = remote {
                for p in &rl.base.initial_peers {
                    if !p.trim().is_empty() {
                        direct_peers.push(p.trim().to_string());
                    }
                }
            }

            let app_cb = app.clone();
            torrent::download_base_torrent(
                &source_str,
                torrent_bytes,
                &direct_peers,
                &cache_base,
                &cancel,
                move |ev| emit_progress(&app_cb, ev),
            )
            .await?
        };

        let packs = find_pack_archives(&pack_root);
        if packs.is_empty() {
            return Err(anyhow::anyhow!(
                "В папке {} не найдено архивов базы (.tar.zst)",
                pack_root.display()
            ));
        }

        // Copy manifest.json.zst into .cache/manifest.json.zst for future integrity checks
        let mut base_version = remote
            .as_ref()
            .map(|r| r.base_version.clone())
            .unwrap_or_else(|| "1.0.0".to_string());
        if let Some(mpath) = find_manifest_in_dir(&pack_root) {
            let _ = fs::create_dir_all(install_dir.join(".cache"));
            let dst_m = install_dir.join(".cache").join("manifest.json.zst");
            if mpath != dst_m {
                let _ = fs::copy(&mpath, &dst_m);
            }
            if let Ok(b) = fs::read(&mpath) {
                if let Ok(m) = manifest::load_manifest_zst_bytes(&b) {
                    base_version = m.version;
                }
            }
        }

        // Extract all packs sequentially
        let total_packs = packs.len();
        let delete_after = source_mode == "torrent" && !settings.keep_seed_archives;

        for (idx, pack_path) in packs.iter().enumerate() {
            let pname = pack_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("archive.tar.zst")
                .to_string();
            let title = format!("Распаковка базы ({}/{}): {}", idx + 1, total_packs, pname);

            emit_progress(
                &app,
                ProgressEvent {
                    phase: "extract".into(),
                    title: title.clone(),
                    detail: "Подготовка...".into(),
                    percent: Some(((idx as f64) * 100.0) / (total_packs as f64)),
                    speed_bps: 0,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    peers: 0,
                    active: true,
                },
            );

            let p_clone = pack_path.clone();
            let id_clone = install_dir.clone();
            let cancel_clone = cancel.clone();
            let app_cb = app.clone();
            let title_clone = title.clone();

            tokio::task::spawn_blocking(move || {
                extract_tar_zst(&p_clone, &id_clone, &[], false, &cancel_clone, |files, bytes, cur| {
                    emit_progress(
                        &app_cb,
                        ProgressEvent {
                            phase: "extract".into(),
                            title: title_clone.clone(),
                            detail: format!("Файлов: {} · {}", files, cur),
                            percent: Some(
                                (((idx as f64) + 0.5) * 100.0 / (total_packs as f64)).min(99.0),
                            ),
                            speed_bps: 0,
                            downloaded_bytes: bytes,
                            total_bytes: 0,
                            peers: 0,
                            active: true,
                        },
                    );
                })
            })
            .await??;

            if delete_after {
                let _ = fs::remove_file(pack_path);
            }
        }

        // Auto-configure portable ModOrganizer.ini, native resolution in skyrimprefs.ini, steam_appid.txt!
        setup::post_install_configure(&install_dir, true)?;
        save_installed_state(&install_dir, &base_version)?;

        // Automatically chain any available delta patches beyond base_version!
        if let Some(ref rl) = remote {
            if version_gt(&rl.latest_version, &base_version) {
                let app_cb = app.clone();
                updater::apply_patch_chain(
                    &install_dir,
                    &settings,
                    &base_version,
                    rl,
                    &cancel,
                    move |ev| emit_progress(&app_cb, ev),
                )
                .await?;
            }
        }

        Ok(())
    }
    .await;

    state.busy.store(false, Ordering::SeqCst);
    emit_progress(
        &app,
        ProgressEvent {
            phase: if res.is_ok() { "done" } else { "error" }.into(),
            title: if res.is_ok() {
                "Kamen Modpack успешно установлен".into()
            } else {
                "Установка не завершена".into()
            },
            detail: res
                .as_ref()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "Пути MO2 и разрешение экрана настроены автоматически — можно играть!".into()),
            percent: Some(100.0),
            speed_bps: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            peers: 0,
            active: false,
        },
    );

    res.map_err(|e| e.to_string())?;
    Ok(build_status(&state, None).await)
}

#[tauri::command]
async fn apply_updates(app: AppHandle, state: State<'_, AppState>) -> Result<LauncherStatus, String> {
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("Уже выполняется другая операция".into());
    }
    state.cancel.store(false, Ordering::Relaxed);

    let settings = state.settings.lock().unwrap().clone();
    let install_dir = PathBuf::from(&settings.install_dir);
    let cancel = state.cancel.clone();

    let res: anyhow::Result<String> = async {
        let cur = load_installed_state(&install_dir)
            .ok_or_else(|| anyhow::anyhow!("Сборка ещё не установлена"))?;
        let cached_remote = state.remote_latest.lock().unwrap().clone();
        let remote = match cached_remote {
            Some(r) => r,
            None => {
                let r = updater::fetch_remote_latest(&settings).await?;
                *state.remote_latest.lock().unwrap() = Some(r.clone());
                r
            }
        };
        let app_cb = app.clone();
        updater::apply_patch_chain(
            &install_dir,
            &settings,
            &cur.version,
            &remote,
            &cancel,
            move |ev| emit_progress(&app_cb, ev),
        )
        .await
    }
    .await;

    state.busy.store(false, Ordering::SeqCst);
    emit_progress(
        &app,
        ProgressEvent {
            phase: if res.is_ok() { "done" } else { "error" }.into(),
            title: match &res {
                Ok(v) => format!("Сборка обновлена до v{}", v),
                Err(_) => "Ошибка обновления".into(),
            },
            detail: res
                .as_ref()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "Сохранения и личные настройки не затронуты.".into()),
            percent: Some(100.0),
            speed_bps: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            peers: 0,
            active: false,
        },
    );

    res.map_err(|e| e.to_string())?;
    Ok(build_status(&state, None).await)
}

#[tauri::command]
async fn self_update_launcher(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("Уже выполняется другая операция".into());
    }
    state.cancel.store(false, Ordering::Relaxed);

    let settings = state.settings.lock().unwrap().clone();
    let remote = state.remote_latest.lock().unwrap().clone();
    let cancel = state.cancel.clone();
    let app_cb = app.clone();

    let res = async {
        let rl = remote.ok_or_else(|| anyhow::anyhow!("Нет данных о релизе"))?;
        let info = rl
            .launcher
            .ok_or_else(|| anyhow::anyhow!("В релизе не указана ссылка на обновление лаунчера"))?;
        updater::self_update_launcher(&settings, &info, &cancel, move |ev| {
            emit_progress(&app_cb, ev)
        })
        .await
    }
    .await;

    state.busy.store(false, Ordering::SeqCst);
    match res {
        Ok(_) => {
            app.exit(0);
            Ok(())
        }
        Err(e) => {
            emit_progress(
                &app,
                ProgressEvent {
                    phase: "error".into(),
                    title: "Ошибка обновления лаунчера".into(),
                    detail: e.to_string(),
                    percent: None,
                    speed_bps: 0,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    peers: 0,
                    active: false,
                },
            );
            Err(e.to_string())
        }
    }
}

#[tauri::command]
async fn verify_files(app: AppHandle, state: State<'_, AppState>) -> Result<VerifyReport, String> {
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("Уже выполняется другая операция".into());
    }
    state.cancel.store(false, Ordering::Relaxed);

    let settings = state.settings.lock().unwrap().clone();
    let remote = state.remote_latest.lock().unwrap().clone();
    let install_dir = PathBuf::from(&settings.install_dir);
    let cancel = state.cancel.clone();

    let res: anyhow::Result<VerifyReport> = async {
        let man = match load_local_manifest(&install_dir) {
            Ok(m) => m,
            Err(_) => {
                let rl = remote.ok_or_else(|| {
                    anyhow::anyhow!("Не найден локальный manifest.json.zst и нет подключения к GitHub")
                })?;
                let client = updater::build_http_client()?;
                let bytes = updater::fetch_asset_bytes(
                    &client,
                    &settings.github_repo,
                    &settings.github_token,
                    "manifest.json.zst",
                    &rl.manifest_url,
                )
                .await?;
                let _ = fs::create_dir_all(install_dir.join(".cache"));
                let _ = fs::write(install_dir.join(".cache").join("manifest.json.zst"), &bytes);
                manifest::load_manifest_zst_bytes(&bytes)?
            }
        };

        let app_cb = app.clone();
        let id_clone = install_dir.clone();
        let cancel_clone = cancel.clone();
        tokio::task::spawn_blocking(move || {
            verify_installation(&id_clone, &man, &cancel_clone, move |ev| {
                emit_progress(&app_cb, ev)
            })
        })
        .await?
    }
    .await;

    state.busy.store(false, Ordering::SeqCst);
    match &res {
        Ok(rep) => {
            let ok = rep.missing_count == 0 && rep.corrupted_count == 0;
            emit_progress(
                &app,
                ProgressEvent {
                    phase: if ok { "done" } else { "error" }.into(),
                    title: if ok {
                        format!("Все {} файлов в порядке", rep.total_checked)
                    } else {
                        format!(
                            "Найдены проблемы: отсутствует {}, повреждено {}",
                            rep.missing_count, rep.corrupted_count
                        )
                    },
                    detail: if ok {
                        "Контрольные суммы SHA-256 полностью совпали.".into()
                    } else {
                        rep.sample_issues.join(" · ")
                    },
                    percent: Some(100.0),
                    speed_bps: 0,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    peers: 0,
                    active: false,
                },
            );
        }
        Err(e) => {
            emit_progress(
                &app,
                ProgressEvent {
                    phase: "error".into(),
                    title: "Проверка прервана".into(),
                    detail: e.to_string(),
                    percent: None,
                    speed_bps: 0,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    peers: 0,
                    active: false,
                },
            );
        }
    }

    res.map_err(|e| e.to_string())
}

#[tauri::command]
async fn toggle_seeding(state: State<'_, AppState>, enable: bool) -> Result<LauncherStatus, String> {
    let mut guard = state.seeding.lock().await;
    if !enable {
        if let Some(seed) = guard.take() {
            seed.session.stop().await;
        }
        drop(guard);
        return Ok(build_status(&state, None).await);
    }

    if guard.is_some() {
        drop(guard);
        return Ok(build_status(&state, None).await);
    }

    let settings = state.settings.lock().unwrap().clone();
    let remote = state.remote_latest.lock().unwrap().clone();
    let install_dir = PathBuf::from(&settings.install_dir);
    let cache_base = install_dir.join(".cache").join("base");
    let cached_torrent = install_dir.join(".cache").join("base.torrent");

    let (src, bytes) = if cached_torrent.is_file() {
        (String::new(), Some(fs::read(&cached_torrent).map_err(|e| e.to_string())?))
    } else if !settings.custom_torrent_source.is_empty() {
        (settings.custom_torrent_source.clone(), None)
    } else if let Some(rl) = remote {
        (rl.base.magnet, None)
    } else {
        return Err("Нет .torrent файла или magnet-ссылки для раздачи".into());
    };

    let seed = torrent::start_seeding(&src, bytes, &cache_base)
        .await
        .map_err(|e| e.to_string())?;
    *guard = Some(seed);
    drop(guard);
    Ok(build_status(&state, None).await)
}

#[tauri::command]
fn launch_game(state: State<'_, AppState>) -> Result<(), String> {
    let dir = PathBuf::from(&state.settings.lock().unwrap().install_dir);
    setup::launch_skyrim_skse(&dir).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_mo2(state: State<'_, AppState>) -> Result<(), String> {
    let dir = PathBuf::from(&state.settings.lock().unwrap().install_dir);
    setup::launch_mo2_gui(&dir).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_install_folder(state: State<'_, AppState>) -> Result<(), String> {
    let dir = PathBuf::from(&state.settings.lock().unwrap().install_dir);
    setup::open_in_explorer(&dir).map_err(|e| e.to_string())
}

#[tauri::command]
fn reapply_config(state: State<'_, AppState>) -> Result<(), String> {
    let dir = PathBuf::from(&state.settings.lock().unwrap().install_dir);
    setup::post_install_configure(&dir, true).map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    updater::cleanup_old_launcher_exe();
    tauri::Builder::default()
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            get_launcher_status,
            check_remote_updates,
            pick_install_dir,
            pick_local_base_folder,
            pick_torrent_file,
            save_launcher_settings,
            cancel_active_task,
            install_vcredist,
            start_install_base,
            apply_updates,
            self_update_launcher,
            verify_files,
            toggle_seeding,
            launch_game,
            open_mo2,
            open_install_folder,
            reapply_config,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Kamen Modpack Launcher");
}
