const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWindow } = window.__TAURI__.window;

const appWindow = getCurrentWindow();

let currentStatus = null;
let primaryAction = "check"; // "install" | "update" | "play" | "check"
let isTaskActive = false;
let isCancelling = false;

const el = (id) => document.getElementById(id);

const ICONS = {
  play: `<svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor"><polygon points="6 4 20 12 6 20 6 4"/></svg>`,
  install: `<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>`,
  update: `<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-2.64-6.36L21 8"/><path d="M21 3v5h-5"/></svg>`,
  cancel: `<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round"><line x1="6" y1="6" x2="18" y2="18"/><line x1="18" y1="6" x2="6" y2="18"/></svg>`,
};

function fmtBytes(bytes) {
  if (!bytes || bytes <= 0) return "0 Б";
  const units = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
  let val = bytes;
  let u = 0;
  while (val >= 1024 && u < units.length - 1) {
    val /= 1024;
    u++;
  }
  return `${val.toFixed(u >= 3 ? 2 : 1)} ${units[u]}`;
}

function fmtSpeed(bps) {
  if (!bps || bps <= 0) return "";
  return `${fmtBytes(bps)}/с`;
}

function setProgress({ title, detail, percent, speed_bps, peers, active, cancellable = true }) {
  if (title !== undefined) el("status-title").textContent = title;
  if (detail !== undefined) el("status-detail").textContent = detail;

  const prog = el("main-progress");
  if (!active) {
    prog.value = percent ?? 0;
  } else if (percent === null || percent === undefined) {
    prog.removeAttribute("value");
  } else {
    prog.value = Math.max(0, Math.min(100, percent));
  }

  const metrics = [];
  if (percent !== null && percent !== undefined && active) {
    metrics.push(`${percent.toFixed(1)}%`);
  }
  if (speed_bps > 0) metrics.push(fmtSpeed(speed_bps));
  if (peers > 0) metrics.push(`пиров: ${peers}`);
  el("status-metrics").textContent = metrics.join("  ");

  const wasActive = isTaskActive;
  isTaskActive = Boolean(active && cancellable);
  if (!isTaskActive) {
    isCancelling = false;
  }
  setControlsBusy(Boolean(active));

  // Morph single primary CTA button into "Отменить" while any cancellable install/update/verify runs!
  const btn = el("btn-primary");
  if (isTaskActive) {
    btn.classList.add("is-cancel");
    btn.disabled = isCancelling;
    el("cta-icon").innerHTML = ICONS.cancel;
    el("cta-label").textContent = isCancelling ? "Отмена..." : "Отменить";
  } else if (active) {
    btn.classList.remove("is-cancel");
    btn.disabled = true;
  } else if (wasActive) {
    btn.classList.remove("is-cancel");
    if (currentStatus) renderPrimaryCta(currentStatus);
  }
}

function setControlsBusy(busy) {
  const ids = [
    "btn-verify",
    "btn-open-mo2",
    "btn-local-install",
    "btn-refresh",
    "btn-open-settings",
    "btn-self-update",
    "btn-install-vcredist",
    "btn-quick-dir",
  ];
  for (const id of ids) {
    const node = el(id);
    if (node) node.disabled = busy;
  }
}

function renderPrimaryCta(st) {
  const btn = el("btn-primary");
  const ctaLabel = el("cta-label");
  const ctaIcon = el("cta-icon");

  if (isTaskActive || st.busy) {
    btn.classList.add("is-cancel");
    btn.disabled = isCancelling;
    ctaIcon.innerHTML = ICONS.cancel;
    ctaLabel.textContent = isCancelling ? "Отмена..." : "Отменить";
    return;
  }

  btn.classList.remove("is-cancel");
  btn.disabled = false;

  if (!st.is_installed) {
    primaryAction = "install";
    ctaLabel.textContent = "Установить сборку";
    ctaIcon.innerHTML = ICONS.install;
  } else if (st.update_available) {
    primaryAction = "update";
    ctaLabel.textContent = `Обновить (${fmtBytes(st.pending_patch_bytes)})`;
    ctaIcon.innerHTML = ICONS.update;
  } else {
    primaryAction = "play";
    ctaLabel.textContent = "Играть";
    ctaIcon.innerHTML = ICONS.play;
  }
}

function renderStatus(st) {
  currentStatus = st;
  el("launcher-ver-label").textContent = `v${st.launcher_version}`;

  // Titlebar GitHub connection badge
  const pill = el("conn-pill");
  const pillText = el("conn-pill-text");
  pill.dataset.state = st.remote_state || "checking";
  if (st.remote_state === "ok") {
    pillText.textContent = "GitHub подключён";
  } else if (st.remote_state === "no_release") {
    pillText.textContent = "GitHub: ждёт релиз";
  } else if (st.remote_state === "private_or_missing") {
    pillText.textContent = "GitHub: нет доступа";
  } else if (st.remote_state === "offline") {
    pillText.textContent = "Офлайн-режим";
  } else {
    pillText.textContent = "Проверка GitHub";
  }

  // Installed version with live dot
  const instEl = el("val-installed-ver");
  if (st.is_installed && st.installed_version) {
    const dotCls = st.update_available ? "dot-warn" : "dot-ok";
    instEl.innerHTML = `<span class="inline-dot ${dotCls}" aria-hidden="true"></span>v${st.installed_version}`;
    instEl.className = st.update_available ? "status-warn" : "status-ok";
  } else {
    instEl.innerHTML = `<span class="inline-dot dot-warn" aria-hidden="true"></span>Не установлена`;
    instEl.className = "status-warn";
  }

  // Remote version
  const remEl = el("val-remote-ver");
  if (st.remote_latest) {
    remEl.innerHTML = `<span class="inline-dot dot-ok" aria-hidden="true"></span>v${st.remote_latest.latest_version}`;
    remEl.className = "status-ok";
  } else if (st.remote_state === "no_release") {
    remEl.textContent = "Ожидает v1.0.0";
    remEl.className = "status-warn";
  } else if (st.remote_state === "private_or_missing") {
    remEl.textContent = "Нет доступа";
    remEl.className = "status-warn";
  } else if (st.remote_state === "offline") {
    remEl.textContent = "Офлайн";
    remEl.className = "status-err";
  } else {
    remEl.textContent = "Проверка...";
    remEl.className = "";
  }

  el("val-install-dir").textContent = st.install_dir;
  el("btn-quick-dir").title = `${st.install_dir} — нажмите, чтобы изменить папку`;

  const freeEl = el("val-free-disk");
  freeEl.textContent = fmtBytes(st.free_disk_bytes);
  const lowSpace = !st.is_installed && st.free_disk_bytes < 105 * 1024 ** 3;
  freeEl.className = lowSpace ? "status-err" : "";

  const envEl = el("val-env");
  envEl.textContent = `${st.screen_width}×${st.screen_height} · ${st.vcredist_ok ? "VC++ OK" : "Нет VC++"}`;
  envEl.className = st.vcredist_ok ? "" : "status-warn";

  // Contextual banners
  el("vcredist-banner").hidden = st.vcredist_ok;
  el("launcher-update-banner").hidden = !st.launcher_update_available;
  if (st.launcher_update_available && st.remote_latest?.launcher) {
    el("launcher-update-title").textContent = `Доступен лаунчер v${st.remote_latest.launcher.version}`;
  }

  // Calm remote status notice (never a jarring red box just because v1.0.0 isn't uploaded yet!)
  const rBanner = el("remote-notice-banner");
  if (st.remote_state === "ok" || st.remote_state === "checking") {
    rBanner.hidden = true;
  } else if (st.remote_state === "no_release") {
    rBanner.className = "notice-banner notice-info";
    el("remote-notice-title").textContent = "Репозиторий GitHub подключён";
    el("remote-notice-text").textContent = "Первый релиз v1.0.0 ещё не опубликован. Вы уже можете установить сборку из локальной папки или .torrent.";
    rBanner.hidden = false;
  } else if (st.remote_state === "private_or_missing") {
    rBanner.className = "notice-banner notice-warn";
    el("remote-notice-title").textContent = "Репозиторий GitHub закрыт или не найден";
    el("remote-notice-text").textContent = st.remote_error || "Откройте репозиторий или укажите токен доступа в настройках.";
    rBanner.hidden = false;
  } else {
    rBanner.className = "notice-banner notice-error";
    el("remote-notice-title").textContent = "Нет связи с GitHub";
    el("remote-notice-text").textContent = st.remote_error || "Проверьте подключение к интернету.";
    rBanner.hidden = false;
  }

  // Changelog
  const clNode = el("changelog-list");
  clNode.innerHTML = "";
  const entries = st.remote_latest?.changelog || [];
  if (entries.length === 0) {
    const p = document.createElement("p");
    p.className = "muted-note";
    p.textContent = st.remote_state === "no_release"
      ? "Как только вы опубликуете релиз v1.0.0 на GitHub, здесь автоматически появятся описания версий и патчей."
      : "Список изменений появится после подключения к релизу на GitHub.";
    clNode.appendChild(p);
  } else {
    for (const item of entries) {
      const box = document.createElement("article");
      box.className = "changelog-item";

      const head = document.createElement("div");
      head.className = "changelog-head";
      const ver = document.createElement("span");
      ver.className = "changelog-ver";
      ver.textContent = `Версия ${item.version}`;
      const dt = document.createElement("span");
      dt.className = "changelog-date";
      dt.textContent = item.date || "";
      head.append(ver, dt);

      const notes = document.createElement("p");
      notes.className = "changelog-notes";
      notes.textContent = item.notes || "";

      box.append(head, notes);
      clNode.appendChild(box);
    }
  }

  // Background seeding toggle
  const seedWrap = el("seed-toggle-wrap");
  seedWrap.hidden = !st.has_seed_cache;
  el("chk-seeding").checked = Boolean(st.is_seeding);

  // Tool button availability
  el("btn-verify").disabled = st.busy || !st.is_installed;
  el("btn-open-mo2").disabled = st.busy || !st.is_installed;

  // Primary CTA state + icon
  renderPrimaryCta(st);
  if (!st.busy && !isTaskActive) {
    if (!st.is_installed) {
      const dlInfo = st.remote_latest?.base?.total_download_bytes
        ? `Размер базы: ~${fmtBytes(st.remote_latest.base.total_download_bytes)} (встроенный торрент с паузой и докачкой).`
        : "Выберите папку установки и скачайте базу через торрент или из локальной папки.";
      el("status-title").textContent = "Сборка не установлена";
      el("status-detail").textContent = dlInfo;
    } else if (st.update_available) {
      el("status-title").textContent = `Доступно обновление до v${st.remote_latest.latest_version}`;
      el("status-detail").textContent = `Будет применено патчей: ${st.pending_patch_count}. Сейвы и настройки графики не затронутся.`;
    } else {
      el("status-title").textContent = `Установлена актуальная версия v${st.installed_version}`;
      el("status-detail").textContent = "Запуск сразу через SKSE (Mod Organizer 2 настроен автоматически).";
    }
  }
}

async function refreshAll() {
  setProgress({
    title: "Проверка обновлений...",
    detail: "Подключение к GitHub Releases",
    percent: null,
    speed_bps: 0,
    peers: 0,
    active: true,
    cancellable: false,
  });
  try {
    const st = await invoke("check_remote_updates");
    setProgress({ active: false, percent: st.is_installed ? 100 : 0 });
    renderStatus(st);
  } catch (err) {
    setProgress({
      title: "Ошибка проверки обновлений",
      detail: String(err),
      percent: 0,
      active: false,
    });
  }
}

// =============================================================================
// EVENT HANDLERS
// =============================================================================
el("btn-minimize").addEventListener("click", () => appWindow.minimize());
el("btn-close").addEventListener("click", () => appWindow.close());
el("btn-refresh").addEventListener("click", () => refreshAll());
el("btn-quick-dir").addEventListener("click", async () => {
  const st = await invoke("pick_install_dir");
  renderStatus(st);
});

el("btn-primary").addEventListener("click", async () => {
  // If any task is currently running, the primary button IS the Cancel button!
  if (isTaskActive) {
    if (isCancelling) return;
    isCancelling = true;
    el("btn-primary").disabled = true;
    el("cta-label").textContent = "Отмена...";
    el("status-detail").textContent = "Остановка операции и освобождение файлов...";
    await invoke("cancel_active_task");
    return;
  }

  if (!currentStatus) return;
  try {
    if (primaryAction === "play") {
      await invoke("launch_game");
      el("status-title").textContent = "Запуск Skyrim SE (SKSE)...";
      el("status-detail").textContent = "Окно игры откроется через несколько секунд. Убедитесь, что Steam запущен.";
    } else if (primaryAction === "update") {
      setProgress({ title: "Запуск обновления...", detail: "Подключение к GitHub Releases", percent: null, speed_bps: 0, peers: 0, active: true });
      const st = await invoke("apply_updates");
      setProgress({ active: false, percent: 100 });
      renderStatus(st);
    } else if (primaryAction === "install") {
      setProgress({ title: "Подготовка к установке...", detail: "Инициализация торрент-движка", percent: null, speed_bps: 0, peers: 0, active: true });
      const st = await invoke("start_install_base", {
        sourceMode: "torrent",
        localFolder: null,
        torrentOverride: null,
      });
      setProgress({ active: false, percent: st.is_installed ? 100 : 0 });
      renderStatus(st);
    } else {
      await refreshAll();
    }
  } catch (err) {
    setProgress({
      title: "Операция остановлена",
      detail: String(err),
      percent: 0,
      active: false,
    });
    const st = await invoke("get_launcher_status");
    renderStatus(st);
  }
});

el("btn-verify").addEventListener("click", async () => {
  try {
    await invoke("verify_files");
  } catch (err) {
    setProgress({
      title: "Ошибка проверки файлов",
      detail: String(err),
      percent: 0,
      active: false,
    });
  } finally {
    const st = await invoke("get_launcher_status");
    renderStatus(st);
  }
});

el("btn-open-mo2").addEventListener("click", async () => {
  try {
    await invoke("open_mo2");
  } catch (err) {
    el("status-detail").textContent = String(err);
  }
});

el("btn-open-folder").addEventListener("click", async () => {
  try {
    await invoke("open_install_folder");
  } catch (err) {
    el("status-detail").textContent = String(err);
  }
});

el("btn-local-install").addEventListener("click", async () => {
  try {
    const folder = await invoke("pick_local_base_folder");
    if (!folder) return;
    const st = await invoke("start_install_base", {
      sourceMode: "local",
      localFolder: folder,
      torrentOverride: null,
    });
    renderStatus(st);
  } catch (err) {
    setProgress({
      title: "Установка из папки не завершена",
      detail: String(err),
      percent: 0,
      active: false,
    });
    const st = await invoke("get_launcher_status");
    renderStatus(st);
  }
});

el("btn-install-vcredist").addEventListener("click", async () => {
  try {
    const st = await invoke("install_vcredist");
    renderStatus(st);
  } catch (err) {
    el("status-detail").textContent = String(err);
  }
});

el("btn-self-update").addEventListener("click", async () => {
  try {
    await invoke("self_update_launcher");
  } catch (err) {
    el("status-detail").textContent = String(err);
  }
});

el("chk-seeding").addEventListener("change", async (e) => {
  try {
    const st = await invoke("toggle_seeding", { enable: e.target.checked });
    renderStatus(st);
  } catch (err) {
    e.target.checked = !e.target.checked;
    el("status-detail").textContent = String(err);
  }
});

// =============================================================================
// SETTINGS NATIVE <DIALOG>
// =============================================================================
const settingsDlg = el("settings-dialog");

function openSettingsModal() {
  if (!currentStatus) return;
  el("inp-install-dir").value = currentStatus.install_dir;
  el("inp-github-repo").value = currentStatus.github_repo;
  el("inp-github-token").value = "";
  el("inp-github-token").placeholder = currentStatus.github_token_set
    ? "Токен сохранён (введите новый для замены)"
    : "Не задан (публичный доступ)";
  el("inp-torrent-src").value = currentStatus.custom_torrent_source || "";
  el("inp-direct-peer").value = currentStatus.direct_peer || "";
  el("inp-keep-seed").checked = Boolean(currentStatus.keep_seed_archives);
  settingsDlg.showModal();
}

el("btn-open-settings").addEventListener("click", openSettingsModal);
el("btn-error-settings").addEventListener("click", openSettingsModal);
el("btn-close-settings").addEventListener("click", () => settingsDlg.close("cancel"));
el("btn-cancel-settings").addEventListener("click", () => settingsDlg.close("cancel"));

if (!("closedBy" in HTMLDialogElement.prototype)) {
  const outside = (e) => {
    const r = settingsDlg.getBoundingClientRect();
    return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
  };
  let downOutside = false;
  settingsDlg.addEventListener("pointerdown", (e) => { downOutside = outside(e); });
  settingsDlg.addEventListener("pointerup", (e) => {
    if (downOutside && outside(e)) settingsDlg.close("cancel");
  });
}

el("btn-browse-dir").addEventListener("click", async () => {
  const st = await invoke("pick_install_dir");
  renderStatus(st);
  el("inp-install-dir").value = st.install_dir;
});

el("btn-browse-torrent").addEventListener("click", async () => {
  const f = await invoke("pick_torrent_file");
  if (f) el("inp-torrent-src").value = f;
});

el("btn-reapply-config").addEventListener("click", async () => {
  try {
    await invoke("reapply_config");
    el("status-title").textContent = "Конфигурация обновлена";
    el("status-detail").textContent = "Пути ModOrganizer.ini и разрешение экрана успешно переприменены.";
    settingsDlg.close("cancel");
  } catch (err) {
    el("status-detail").textContent = String(err);
  }
});

el("settings-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const tokInput = el("inp-github-token").value;
  try {
    const st = await invoke("save_launcher_settings", {
      installDir: el("inp-install-dir").value,
      githubRepo: el("inp-github-repo").value,
      githubToken: tokInput.length > 0 ? tokInput : null,
      keepSeedArchives: el("inp-keep-seed").checked,
      customTorrentSource: el("inp-torrent-src").value,
      directPeer: el("inp-direct-peer").value,
    });
    renderStatus(st);
    settingsDlg.close("save");
    await refreshAll();
  } catch (err) {
    el("status-detail").textContent = String(err);
  }
});

settingsDlg.addEventListener("close", () => {
  settingsDlg.returnValue = "";
});

// =============================================================================
// BOOTSTRAP
// =============================================================================
listen("launcher-progress", (event) => {
  setProgress(event.payload);
});

(async () => {
  try {
    const st = await invoke("get_launcher_status");
    renderStatus(st);
  } catch (err) {
    el("status-detail").textContent = String(err);
  }
  await refreshAll();
})();
