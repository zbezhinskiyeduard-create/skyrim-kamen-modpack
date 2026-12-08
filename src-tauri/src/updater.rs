use crate::config::{
    save_installed_state, LauncherReleaseInfo, LauncherSettings, PatchReleaseInfo, ProgressEvent,
    RemoteLatest,
};
use crate::fs_utils::{extract_tar_zst, is_preserved_rel_path, safe_join, sha256_file};
use crate::setup::post_install_configure;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

pub fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("KamenModpackLauncher/1.0")
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .context("Failed to initialize HTTP client")
}

/// Downloads bytes from a GitHub Release asset URL or direct URL.
/// If `token` is non-empty and the URL points to a GitHub release asset, automatically resolves
/// the private-repo asset via GitHub Releases API!
pub async fn fetch_asset_bytes(
    client: &reqwest::Client,
    repo: &str,
    token: &str,
    asset_name_hint: &str,
    direct_url: &str,
) -> Result<Vec<u8>> {
    if !token.trim().is_empty() && direct_url.contains("github.com") {
        // Resolve via GitHub API for private repos
        if let Ok(bytes) = fetch_private_github_asset(client, repo, token, asset_name_hint, direct_url).await {
            return Ok(bytes);
        }
    }

    let mut req = client.get(direct_url).header(USER_AGENT, "KamenModpackLauncher/1.0");
    if !token.trim().is_empty() {
        req = req.header(AUTHORIZATION, format!("Bearer {}", token.trim()));
    }
    let resp = req.send().await.with_context(|| format!("HTTP error fetching {}", direct_url))?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "Сервер вернул HTTP {} при загрузке {}",
            resp.status().as_u16(),
            asset_name_hint
        ));
    }
    Ok(resp.bytes().await?.to_vec())
}

async fn resolve_private_asset_api_url(
    client: &reqwest::Client,
    repo: &str,
    token: &str,
    asset_name: &str,
    tag_hint: Option<&str>,
) -> Result<String> {
    let api_url = match tag_hint {
        Some(tag) => format!("https://api.github.com/repos/{}/releases/tags/{}", repo, tag),
        None => format!("https://api.github.com/repos/{}/releases/latest", repo),
    };
    let resp = client
        .get(&api_url)
        .header(USER_AGENT, "KamenModpackLauncher/1.0")
        .header(ACCEPT, "application/vnd.github+json")
        .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(anyhow!("GitHub API HTTP {}", resp.status().as_u16()));
    }
    let val: serde_json::Value = resp.json().await?;
    if let Some(assets) = val.get("assets").and_then(|a| a.as_array()) {
        for a in assets {
            if a.get("name").and_then(|n| n.as_str()) == Some(asset_name) {
                if let Some(url) = a.get("url").and_then(|u| u.as_str()) {
                    return Ok(url.to_string());
                }
            }
        }
    }
    Err(anyhow!("Asset '{}' not found in GitHub release", asset_name))
}

fn extract_tag_from_github_url(url: &str) -> Option<String> {
    // .../releases/download/v1.0.1/file.tar.zst
    let marker = "/releases/download/";
    let idx = url.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let tag = rest.split('/').next()?;
    if !tag.is_empty() {
        Some(tag.to_string())
    } else {
        None
    }
}

async fn fetch_private_github_asset(
    client: &reqwest::Client,
    repo: &str,
    token: &str,
    asset_name: &str,
    direct_url: &str,
) -> Result<Vec<u8>> {
    let tag = extract_tag_from_github_url(direct_url);
    let api_asset_url =
        resolve_private_asset_api_url(client, repo, token, asset_name, tag.as_deref()).await?;
    let resp = client
        .get(&api_asset_url)
        .header(USER_AGENT, "KamenModpackLauncher/1.0")
        .header(ACCEPT, "application/octet-stream")
        .header(AUTHORIZATION, format!("Bearer {}", token.trim()))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(anyhow!("Asset download HTTP {}", resp.status().as_u16()));
    }
    Ok(resp.bytes().await?.to_vec())
}

#[derive(Debug, Clone)]
pub enum RemoteFetchOutcome {
    Ok(RemoteLatest),
    NoReleaseYet(String),
    PrivateOrMissing(String),
    Offline(String),
}

pub async fn fetch_remote_latest_classified(settings: &LauncherSettings) -> RemoteFetchOutcome {
    let client = match build_http_client() {
        Ok(c) => c,
        Err(e) => return RemoteFetchOutcome::Offline(e.to_string()),
    };
    let repo = settings.github_repo.trim();
    let direct_url = format!(
        "https://github.com/{}/releases/latest/download/latest.json",
        repo
    );

    match fetch_asset_bytes(&client, repo, &settings.github_token, "latest.json", &direct_url).await {
        Ok(bytes) => match serde_json::from_slice::<RemoteLatest>(&bytes) {
            Ok(latest) => RemoteFetchOutcome::Ok(latest),
            Err(e) => RemoteFetchOutcome::Offline(format!("Некорректный latest.json: {}", e)),
        },
        Err(first_err) => {
            // Distinguish "repo is reachable & open, just no v1.0.0 Release published yet" vs private/404 vs offline
            let api_repo = format!("https://api.github.com/repos/{}", repo);
            let mut req = client
                .get(&api_repo)
                .header(USER_AGENT, "KamenModpackLauncher/1.0")
                .header(ACCEPT, "application/vnd.github+json");
            if !settings.github_token.trim().is_empty() {
                req = req.header(AUTHORIZATION, format!("Bearer {}", settings.github_token.trim()));
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => RemoteFetchOutcome::NoReleaseYet(
                    format!("Репозиторий {} подключён, но первый релиз v1.0.0 ещё не опубликован.", repo),
                ),
                Ok(resp) if resp.status().as_u16() == 404 || resp.status().as_u16() == 403 => {
                    RemoteFetchOutcome::PrivateOrMissing(format!(
                        "Репозиторий {} недоступен (HTTP {}). Если он приватный, укажите read-only токен в настройках.",
                        repo,
                        resp.status().as_u16()
                    ))
                }
                Ok(_) => RemoteFetchOutcome::Offline(first_err.to_string()),
                Err(_) => RemoteFetchOutcome::Offline(
                    "Нет соединения с GitHub. Проверьте интернет или запустите уже установленную сборку.".into(),
                ),
            }
        }
    }
}

pub async fn fetch_remote_latest(settings: &LauncherSettings) -> Result<RemoteLatest> {
    match fetch_remote_latest_classified(settings).await {
        RemoteFetchOutcome::Ok(l) => Ok(l),
        RemoteFetchOutcome::NoReleaseYet(m)
        | RemoteFetchOutcome::PrivateOrMissing(m)
        | RemoteFetchOutcome::Offline(m) => Err(anyhow!(m)),
    }
}

/// Streams a remote file to disk with real-time progress reporting & cancellation.
pub async fn download_file_with_progress<F>(
    client: &reqwest::Client,
    repo: &str,
    token: &str,
    asset_name: &str,
    direct_url: &str,
    dest_path: &Path,
    phase: &str,
    title: &str,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<()>
where
    F: Fn(ProgressEvent),
{
    let mut download_url = direct_url.to_string();
    let mut use_octet_accept = false;
    if !token.trim().is_empty() && direct_url.contains("github.com") {
        let tag = extract_tag_from_github_url(direct_url);
        if let Ok(api_url) =
            resolve_private_asset_api_url(client, repo, token, asset_name, tag.as_deref()).await
        {
            download_url = api_url;
            use_octet_accept = true;
        }
    }

    let mut req = client
        .get(&download_url)
        .header(USER_AGENT, "KamenModpackLauncher/1.0");
    if !token.trim().is_empty() {
        req = req.header(AUTHORIZATION, format!("Bearer {}", token.trim()));
    }
    if use_octet_accept {
        req = req.header(ACCEPT, "application/octet-stream");
    }

    let resp = req.send().await.with_context(|| format!("Ошибка загрузки {}", asset_name))?;
    if !resp.status().is_success() {
        return Err(anyhow!("HTTP {} при загрузке {}", resp.status().as_u16(), asset_name));
    }

    let total = resp.content_length().unwrap_or(0);
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = dest_path.with_extension("part");
    let mut file = File::create(&tmp_path)?;
    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = 0;
    let t0 = Instant::now();
    let mut last_emit = Instant::now();

    while let Some(chunk_res) = stream.next().await {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(anyhow!("Загрузка отменена"));
        }
        let chunk = chunk_res?;
        file.write_all(&chunk)?;
        downloaded += chunk.len() as u64;

        if last_emit.elapsed().as_millis() >= 120 || (total > 0 && downloaded >= total) {
            let secs = t0.elapsed().as_secs_f64().max(0.05);
            let speed = (downloaded as f64 / secs) as u64;
            let pct = if total > 0 {
                Some((downloaded as f64 * 100.0) / (total as f64))
            } else {
                None
            };
            on_progress(ProgressEvent {
                phase: phase.to_string(),
                title: title.to_string(),
                detail: asset_name.to_string(),
                percent: pct,
                speed_bps: speed,
                downloaded_bytes: downloaded,
                total_bytes: total,
                peers: 0,
                active: true,
            });
            last_emit = Instant::now();
        }
    }

    file.flush()?;
    drop(file);
    if dest_path.exists() {
        let _ = fs::remove_file(dest_path);
    }
    fs::rename(&tmp_path, dest_path)?;
    Ok(())
}

/// Computes the sequential chain of patches from `current_version` to `latest.latest_version`.
pub fn resolve_patch_chain(current_version: &str, latest: &RemoteLatest) -> Vec<PatchReleaseInfo> {
    let mut chain = Vec::new();
    let mut cur = current_version.to_string();
    for _ in 0..64 {
        if cur == latest.latest_version {
            break;
        }
        if let Some(next) = latest.patches.iter().find(|p| p.from_version == cur) {
            chain.push(next.clone());
            cur = next.to_version.clone();
        } else {
            break;
        }
    }
    chain
}

pub async fn apply_patch_chain<F>(
    install_dir: &Path,
    settings: &LauncherSettings,
    current_version: &str,
    latest: &RemoteLatest,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<String>
where
    F: Fn(ProgressEvent) + Send + Sync + Clone + 'static,
{
    let chain = resolve_patch_chain(current_version, latest);
    if chain.is_empty() {
        return Ok(current_version.to_string());
    }

    let client = build_http_client()?;
    let cache_dir = install_dir.join(".cache").join("patches");
    fs::create_dir_all(&cache_dir)?;

    // Fetch updated manifest first so we have accurate preserved_paths
    let man_bytes = fetch_asset_bytes(
        &client,
        &settings.github_repo,
        &settings.github_token,
        "manifest.json.zst",
        &latest.manifest_url,
    )
    .await?;
    let manifest_dest = install_dir.join(".cache").join("manifest.json.zst");
    fs::write(&manifest_dest, &man_bytes)?;
    let manifest = crate::manifest::load_manifest_zst_bytes(&man_bytes)?;

    let mut active_ver = current_version.to_string();
    let total_steps = chain.len();

    for (idx, patch) in chain.iter().enumerate() {
        let step_title = format!(
            "Обновление {} → {} ({}/{})",
            patch.from_version,
            patch.to_version,
            idx + 1,
            total_steps
        );
        let patch_file = cache_dir.join(&patch.filename);

        let need_dl = if patch_file.is_file() && !patch.sha256.is_empty() {
            sha256_file(&patch_file)
                .map(|h| !h.eq_ignore_ascii_case(&patch.sha256))
                .unwrap_or(true)
        } else {
            true
        };

        if need_dl {
            download_file_with_progress(
                &client,
                &settings.github_repo,
                &settings.github_token,
                &patch.filename,
                &patch.url,
                &patch_file,
                "patch",
                &step_title,
                cancel,
                on_progress.clone(),
            )
            .await?;
        }

        if !patch.sha256.is_empty() {
            let actual = sha256_file(&patch_file)?;
            if !actual.eq_ignore_ascii_case(&patch.sha256) {
                let _ = fs::remove_file(&patch_file);
                return Err(anyhow!(
                    "Контрольная сумма патча {} не совпала (файл повреждён при загрузке)",
                    patch.filename
                ));
            }
        }

        on_progress(ProgressEvent {
            phase: "patch".into(),
            title: step_title.clone(),
            detail: format!("Распаковка {} ({} файлов)...", patch.filename, patch.changed_files),
            percent: None,
            speed_bps: 0,
            downloaded_bytes: 0,
            total_bytes: patch.uncompressed_size,
            peers: 0,
            active: true,
        });

        let preserved = manifest.preserved_paths.clone();
        let pf_clone = patch_file.clone();
        let id_clone = install_dir.to_path_buf();
        let cancel_clone = cancel.clone();
        let uncomp_total = patch.uncompressed_size;
        let prog_cb = on_progress.clone();
        let title_clone = step_title.clone();

        let outcome = tokio::task::spawn_blocking(move || {
            extract_tar_zst(
                &pf_clone,
                &id_clone,
                &preserved,
                true, // ALWAYS preserve saves, skyrimprefs.ini, ShaderCache, ModOrganizer.ini!
                &cancel_clone,
                |files_done, bytes_done, cur_file| {
                    let pct = if uncomp_total > 0 {
                        Some(((bytes_done as f64 * 100.0) / (uncomp_total as f64)).min(100.0))
                    } else {
                        None
                    };
                    prog_cb(ProgressEvent {
                        phase: "patch".into(),
                        title: title_clone.clone(),
                        detail: format!("Применено {}: {}", files_done, cur_file),
                        percent: pct,
                        speed_bps: 0,
                        downloaded_bytes: bytes_done,
                        total_bytes: uncomp_total,
                        peers: 0,
                        active: true,
                    });
                },
            )
        })
        .await??;

        // Cleanly delete obsolete files listed in patch (never deleting preserved user files!)
        for rel in outcome.deleted_list {
            if is_preserved_rel_path(&rel, &manifest.preserved_paths) {
                continue;
            }
            if let Ok(target) = safe_join(install_dir, Path::new(&rel)) {
                if target.is_file() {
                    let _ = fs::remove_file(&target);
                }
            }
        }

        // Refresh ModOrganizer.ini from template (never touching user skyrimprefs.ini during updates!)
        post_install_configure(install_dir, false)?;

        active_ver = patch.to_version.clone();
        save_installed_state(install_dir, &active_ver)?;
        let _ = fs::remove_file(&patch_file);
    }

    Ok(active_ver)
}

/// Safe Windows self-update: downloads new exe, renames current running exe to `.old`,
/// puts new exe in place, launches it, and signals caller to exit.
pub async fn self_update_launcher<F>(
    settings: &LauncherSettings,
    info: &LauncherReleaseInfo,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<PathBuf>
where
    F: Fn(ProgressEvent),
{
    let cur_exe = std::env::current_exe().context("Cannot locate current executable")?;
    let new_exe = cur_exe.with_extension("new.exe");
    let old_exe = cur_exe.with_extension("exe.old");

    let client = build_http_client()?;
    let asset_name = info
        .url
        .rsplit('/')
        .next()
        .unwrap_or("KamenModpackLauncher.exe");

    download_file_with_progress(
        &client,
        &settings.github_repo,
        &settings.github_token,
        asset_name,
        &info.url,
        &new_exe,
        "self_update",
        &format!("Обновление лаунчера до v{}", info.version),
        cancel,
        on_progress,
    )
    .await?;

    if !info.sha256.is_empty() {
        let actual = sha256_file(&new_exe)?;
        if !actual.eq_ignore_ascii_case(&info.sha256) {
            let _ = fs::remove_file(&new_exe);
            return Err(anyhow!("Контрольная сумма нового лаунчера не совпала"));
        }
    }

    if old_exe.exists() {
        let _ = fs::remove_file(&old_exe);
    }
    fs::rename(&cur_exe, &old_exe).context("Не удалось переименовать текущий .exe")?;
    if let Err(e) = fs::rename(&new_exe, &cur_exe) {
        let _ = fs::rename(&old_exe, &cur_exe);
        return Err(anyhow!("Не удалось заменить .exe: {}", e));
    }

    std::process::Command::new(&cur_exe).spawn()?;
    Ok(cur_exe)
}

/// Cleans up leftover `.exe.old` from a previous launcher self-update.
pub fn cleanup_old_launcher_exe() {
    if let Ok(cur) = std::env::current_exe() {
        let old = cur.with_extension("exe.old");
        if old.is_file() {
            let _ = fs::remove_file(old);
        }
    }
}
