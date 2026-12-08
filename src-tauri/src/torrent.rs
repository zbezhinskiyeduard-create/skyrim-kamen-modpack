use crate::config::ProgressEvent;
use anyhow::{anyhow, Context, Result};
use librqbit::{
    AddTorrent, AddTorrentOptions, ManagedTorrent, Session, SessionOptions, TorrentStatsState,
};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct SeedingSession {
    pub session: Arc<Session>,
    pub handle: Arc<ManagedTorrent>,
}

/// Verified working public HTTP + UDP trackers injected as fallback alongside torrent's own list.
const EXTRA_TRACKERS: &[&str] = &[
    "http://tracker.opentrackr.org:1337/announce",
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://open.demonii.com:1337/announce",
    "http://t.overflow.biz:6969/announce",
];

fn build_session_options() -> SessionOptions {
    SessionOptions {
        disable_dht: false,
        disable_dht_persistence: true,
        persistence: None,
        listen_port_range: Some(51413..52413),
        enable_upnp_port_forwarding: true,
        fastresume: true,
        ..Default::default()
    }
}

fn parse_socket_addrs(raw: &[String]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for s in raw {
        for part in s.split([',', ';', ' ', '\n', '\r']) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(addr) = trimmed.parse::<SocketAddr>() {
                out.push(addr);
            }
        }
    }
    out
}

/// Downloads a torrent (from magnet URI, HTTP `.torrent` URL, or local `.torrent` file)
/// into `output_dir`, properly distinguishing disk Initialization from Live peer download,
/// with UPnP port forwarding, HTTP+UDP trackers, and optional direct peer addresses.
pub async fn download_base_torrent<F>(
    source: &str,
    torrent_bytes: Option<Vec<u8>>,
    direct_peers: &[String],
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
        detail: "Запуск DHT, UPnP и опрос трекеров".into(),
        percent: None,
        speed_bps: 0,
        downloaded_bytes: 0,
        total_bytes: 0,
        peers: 0,
        active: true,
    });

    let session = Session::new_with_opts(output_dir.to_path_buf(), build_session_options())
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

    let parsed_peers = parse_socket_addrs(direct_peers);
    let add_opts = AddTorrentOptions {
        overwrite: true,
        force_tracker_interval: Some(Duration::from_secs(25)),
        trackers: Some(EXTRA_TRACKERS.iter().map(|s| (*s).to_string()).collect()),
        initial_peers: if parsed_peers.is_empty() {
            None
        } else {
            Some(parsed_peers)
        },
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

        match stats.state {
            TorrentStatsState::Initializing => {
                // During Initializing, progress_bytes tracks local disk check / allocation — NOT network download!
                on_progress(ProgressEvent {
                    phase: "torrent".into(),
                    title: "Проверка и подготовка файлов на диске...".into(),
                    detail: format!(
                        "Подготовка места под кэш базы · {:.2} / {:.2} ГБ (после этого начнётся поиск пиров)",
                        done as f64 / (1024.0 * 1024.0 * 1024.0),
                        total as f64 / (1024.0 * 1024.0 * 1024.0)
                    ),
                    percent: pct,
                    speed_bps: 0,
                    downloaded_bytes: done,
                    total_bytes: total,
                    peers: 0,
                    active: true,
                });
            }
            TorrentStatsState::Error => {
                let err_msg = stats
                    .error
                    .unwrap_or_else(|| "Неизвестная ошибка торрент-движка".into());
                session.stop().await;
                return Err(anyhow!("Ошибка торрента: {}", err_msg));
            }
            TorrentStatsState::Live | TorrentStatsState::Paused => {
                let (speed_bps, live_peers, seen_peers, connecting_peers) =
                    if let Some(live) = &stats.live {
                        let bps = (live.download_speed.mbps * 1_000_000.0 / 8.0) as u64;
                        let ps = &live.snapshot.peer_stats;
                        (bps, ps.live, ps.seen, ps.connecting)
                    } else {
                        (0, 0, 0, 0)
                    };

                let detail = if stats.finished {
                    "Загрузка завершена — подготовка к распаковке".to_string()
                } else if total == 0 {
                    format!(
                        "Получение метаданных торрента · пиров: {} (найдено: {})",
                        live_peers, seen_peers
                    )
                } else if live_peers == 0 {
                    format!(
                        "Поиск сидов (найдено: {}, подключение: {}) · {:.2} / {:.2} ГБ",
                        seen_peers,
                        connecting_peers,
                        done as f64 / (1024.0 * 1024.0 * 1024.0),
                        total as f64 / (1024.0 * 1024.0 * 1024.0)
                    )
                } else {
                    format!(
                        "Скачивание базы · активных пиров: {} · {:.2} / {:.2} ГБ",
                        live_peers,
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
                    peers: live_peers,
                    active: true,
                });

                if stats.finished {
                    break;
                }
            }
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
    let session = Session::new_with_opts(cache_dir.to_path_buf(), build_session_options())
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
                trackers: Some(EXTRA_TRACKERS.iter().map(|s| (*s).to_string()).collect()),
                ..Default::default()
            }),
        )
        .await?;
    let handle = resp
        .into_handle()
        .ok_or_else(|| anyhow!("Не удалось запустить раздачу торрента"))?;

    Ok(SeedingSession { session, handle })
}
