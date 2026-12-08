use crate::config::ProgressEvent;
use anyhow::{anyhow, Context, Result};
use librqbit::{AddTorrent, AddTorrentOptions, ManagedTorrent, Session, SessionOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct SeedingSession {
    pub session: Arc<Session>,
    pub handle: Arc<ManagedTorrent>,
}

/// Downloads a torrent (from magnet URI, HTTP `.torrent` URL, or local `.torrent` file)
/// into `output_dir`, streaming real-time progress events until complete or cancelled.
pub async fn download_base_torrent<F>(
    source: &str,
    torrent_bytes: Option<Vec<u8>>,
    output_dir: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: F,
) -> Result<PathBuf>
where
    F: Fn(ProgressEvent),
{
    std::fs::create_dir_all(output_dir)?;

    on_progress(ProgressEvent {
        phase: "torrent".into(),
        title: "Подключение к торрент-сети...".into(),
        detail: "Поиск пиров и метаданных (DHT + трекеры)".into(),
        percent: None,
        speed_bps: 0,
        downloaded_bytes: 0,
        total_bytes: 0,
        peers: 0,
        active: true,
    });

    let opts = SessionOptions {
        disable_dht: false,
        persistence: None,
        ..Default::default()
    };

    let session = Session::new_with_opts(output_dir.to_path_buf(), opts)
        .await
        .context("Не удалось инициализировать встроенный BitTorrent-движок")?;

    let add = if let Some(bytes) = torrent_bytes {
        AddTorrent::from_bytes(bytes)
    } else if Path::new(source).is_file() {
        let bytes = std::fs::read(source)
            .with_context(|| format!("Не удалось прочитать .torrent файл: {}", source))?;
        AddTorrent::from_bytes(bytes)
    } else {
        AddTorrent::from_url(source)
    };

    let add_opts = AddTorrentOptions {
        overwrite: true,
        ..Default::default()
    };

    let resp = session
        .add_torrent(add, Some(add_opts))
        .await
        .context("Не удалось добавить торрент базы сборки")?;

    let handle = resp
        .into_handle()
        .ok_or_else(|| anyhow!("Торрент не вернул активную задачу загрузки"))?;

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = session.pause(&handle).await;
            session.stop().await;
            return Err(anyhow!("Загрузка базы отменена"));
        }

        let stats = handle.stats();
        let total = stats.total_bytes;
        let done = stats.progress_bytes;
        let pct = if total > 0 {
            Some(((done as f64 * 100.0) / (total as f64)).min(100.0))
        } else {
            None
        };

        let (speed_bps, peers) = if let Some(live) = &stats.live {
            let bps = (live.download_speed.mbps * 1_000_000.0 / 8.0) as u64;
            (bps, live.snapshot.peer_stats.live)
        } else {
            (0, 0)
        };

        let detail = if stats.finished {
            "Загрузка завершена — подготовка к распаковке".to_string()
        } else if total == 0 {
            format!("Получение метаданных торрента · пиров: {}", peers)
        } else {
            format!(
                "Скачивание базы · пиров: {} · {:.2} / {:.2} ГБ",
                peers,
                done as f64 / (1024.0 * 1024.0 * 1024.0),
                total as f64 / (1024.0 * 1024.0 * 1024.0)
            )
        };

        on_progress(ProgressEvent {
            phase: "torrent".into(),
            title: "Скачивание базы Kamen Modpack".into(),
            detail,
            percent: pct,
            speed_bps,
            downloaded_bytes: done,
            total_bytes: total,
            peers,
            active: true,
        });

        if stats.finished {
            break;
        }

        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    session.stop().await;
    Ok(output_dir.to_path_buf())
}

/// Starts background seeding of an already-downloaded base archive folder to help friends download faster.
pub async fn start_seeding(
    source: &str,
    torrent_bytes: Option<Vec<u8>>,
    cache_dir: &Path,
) -> Result<SeedingSession> {
    let opts = SessionOptions {
        disable_dht: false,
        persistence: None,
        ..Default::default()
    };
    let session = Session::new_with_opts(cache_dir.to_path_buf(), opts)
        .await
        .context("Не удалось запустить раздачу")?;

    let add = if let Some(bytes) = torrent_bytes {
        AddTorrent::from_bytes(bytes)
    } else if Path::new(source).is_file() {
        AddTorrent::from_bytes(std::fs::read(source)?)
    } else {
        AddTorrent::from_url(source)
    };

    let resp = session
        .add_torrent(
            add,
            Some(AddTorrentOptions {
                overwrite: true,
                ..Default::default()
            }),
        )
        .await?;
    let handle = resp
        .into_handle()
        .ok_or_else(|| anyhow!("Не удалось запустить раздачу торрента"))?;

    Ok(SeedingSession { session, handle })
}
