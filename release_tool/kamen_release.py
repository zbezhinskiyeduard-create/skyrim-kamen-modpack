#!/usr/bin/env python3
"""
Kamen Modpack Release & Delta-Patch Builder (Python 3.14+ native zstd, zero pip dependencies!)

Commands:
  python kamen_release.py audit
      Dry-run scan of your Skyrim + MO2 setup. Reports exact file count, raw size,
      included/excluded breakdown, and checks required files.

  python kamen_release.py build-base --version 1.0.0 --notes "Первый релиз Kamen Modpack"
      Builds the clean All-in-One portable base inside <releases_dir>/v1.0.0/:
        - 01_stock_game.tar.zst
        - 02_mo2_core.tar.zst
        - 03_mods_part1.tar.zst ... (balanced ~16 GB raw / ~11 GB compressed packs)
        - manifest.json.zst  (SHA-256 of EVERY file in the release)
        - KamenModpack_v1.0.0.torrent  (ready to seed in qBittorrent or the Launcher!)
        - latest.json        (ready to upload to GitHub Release)

  python kamen_release.py build-patch --version 1.0.1 --prev 1.0.0 --notes "Фиксы ножен и Элтриса"
      Diffs your current live MO2/Stock Game against the previous release manifest:
        - Packs ONLY added/modified files + deleted.json into patch_v1.0.1.tar.zst
        - Writes updated manifest.json.zst and updated latest.json (appending patch chain)
        - Upload just patch_v1.0.1.tar.zst, manifest.json.zst, and latest.json to GitHub Releases!

  python kamen_release.py verify <install_dir> --manifest <path_to_manifest.json.zst>
      Verifies every non-preserved file in an installed Kamen Modpack directory by SHA-256.
"""

import argparse
import concurrent.futures
import hashlib
import io
import json
import os
import posixpath
import shutil
import sys
import tarfile
import time
import urllib.parse
from compression import zstd
from datetime import datetime, timezone
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_CONFIG = SCRIPT_DIR / "config.json"

# =============================================================================
# CLEAN RELEASE FILTERS
# =============================================================================
STOCK_ROOT_WHITELIST = {
    "skyrimse.exe",
    "skyrimselauncher.exe",
    "skse64_1_7_104.dll",
    "skse64_loader.exe",
    "bink2w64.dll",
    "steam_api64.dll",
    "skyrim.ccc",
    "skyrimreservedaddonindexes.txt",
    "skyrim_default.ini",
    "low.ini",
    "medium.ini",
    "high.ini",
    "ultra.ini",
    "controlmap_custom.txt",
}

STOCK_DATA_EXTS = {".esm", ".esl", ".esp", ".bsa", ".bik", ".ini"}

MO2_ROOT_EXCLUDE_DIRS = {
    "downloads",
    "logs",
    "crashdumps",
    "webcache",
    "loot",
    "tutorials",
    "mods",
    "overwrite",
    "profiles",
}

MO2_ROOT_EXCLUDE_FILES = {
    "modorganizer.ini",
    "modorganizer.ini.bak_pre_ck",
    "dump_running_process.bat",
    "nxmhandler.ini",
}

OVERWRITE_EXCLUDE_PREFIXES = (
    "shadercache/",
    "skse/plugins/campfiredata/",
    "skse/plugins/vigilant/",
    "skse/plugins/glenmoril/",
    "skse/mmsf.bin",
    "interface/modex/user/",
)

SKIP_FILE_NAMES = {"thumbs.db", "desktop.ini", ".ds_store"}
SKIP_FILE_SUFFIXES = (".log", ".dmp", ".tmp", ".bak")


def load_config(path: Path) -> dict:
    with open(path, "r", encoding="utf-8") as f:
        return json.load(f)


def fmt_bytes(n: int) -> str:
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1024.0:
            return f"{n:.2f} {unit}"
        n /= 1024.0
    return f"{n:.2f} PB"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1024 * 1024):
            h.update(chunk)
    return h.hexdigest()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def read_active_mods(mo2_dir: Path, profile: str) -> tuple[list[str], list[str]]:
    modlist = mo2_dir / "profiles" / profile / "modlist.txt"
    if not modlist.exists():
        raise FileNotFoundError(f"Missing modlist.txt: {modlist}")
    active, disabled = [], []
    with open(modlist, "r", encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("+"):
                active.append(line[1:])
            elif line.startswith("-"):
                disabled.append(line[1:])
    return active, disabled


def generate_clean_mo2_ini_template(mo2_dir: Path, profile: str) -> bytes:
    """
    Produces a clean portable ModOrganizer.ini.template where {{INSTALL_DIR}} and
    {{INSTALL_DIR_ESC}} are replaced at install time by KamenModpackLauncher.exe.
    Removes author-only dev tools (LOOT/SSEEdit/DynDOLOD/CreationKit paths).
    """
    src_ini = mo2_dir / "ModOrganizer.ini"
    # Keep visual/USVFS settings from [Settings] while sanitizing [General] and [customExecutables]
    settings_lines = []
    in_settings = False
    if src_ini.exists():
        with open(src_ini, "r", encoding="utf-8", errors="replace") as f:
            for line in f:
                s = line.strip()
                if s.startswith("[") and s.endswith("]"):
                    in_settings = (s == "[Settings]")
                    continue
                if in_settings and s:
                    settings_lines.append(line.rstrip("\r\n"))

    lines = [
        "[General]",
        "first_start=false",
        "gameName=Skyrim Special Edition",
        "gamePath=@ByteArray({{INSTALL_DIR_ESC}}\\\\Stock Game)",
        f"selected_profile=@ByteArray({profile})",
        "version=2.5.2",
        "game_edition=Steam",
        "",
        "[Settings]",
    ]
    if settings_lines:
        lines.extend(settings_lines)
    else:
        lines.extend([
            "profile_local_inis=true",
            "profile_local_saves=true",
            "style=skyrim.qss",
            "force_enable_core_files=true",
            "lock_gui=true",
            "skip_file_suffixes=.mohidden",
            "skip_directories=.git",
        ])

    lines.extend([
        "",
        "[customExecutables]",
        "1\\arguments=",
        "1\\binary={{INSTALL_DIR_FWD}}/Stock Game/skse64_loader.exe",
        "1\\hide=false",
        "1\\ownicon=true",
        "1\\steamAppID=",
        "1\\title=SKSE",
        "1\\toolbar=true",
        "1\\workingDirectory={{INSTALL_DIR_FWD}}/Stock Game",
        "2\\arguments=",
        "2\\binary={{INSTALL_DIR_FWD}}/Stock Game/SkyrimSE.exe",
        "2\\hide=false",
        "2\\ownicon=true",
        "2\\steamAppID=",
        "2\\title=Skyrim Special Edition",
        "2\\toolbar=false",
        "2\\workingDirectory={{INSTALL_DIR_FWD}}/Stock Game",
        "3\\arguments=",
        "3\\binary={{INSTALL_DIR_FWD}}/Stock Game/SkyrimSELauncher.exe",
        "3\\hide=false",
        "3\\ownicon=true",
        "3\\steamAppID=",
        "3\\title=Skyrim Special Edition Launcher",
        "3\\toolbar=false",
        "3\\workingDirectory={{INSTALL_DIR_FWD}}/Stock Game",
        "4\\arguments=\"{{INSTALL_DIR_ESC}}\\\\Stock Game\\\\Data\"",
        "4\\binary={{INSTALL_DIR_FWD}}/MO2/explorer++/Explorer++.exe",
        "4\\hide=false",
        "4\\ownicon=true",
        "4\\steamAppID=",
        "4\\title=Explore Virtual Folder",
        "4\\toolbar=false",
        "4\\workingDirectory={{INSTALL_DIR_FWD}}/MO2/explorer++",
        "size=4",
        "",
    ])
    return ("\n".join(lines)).encode("utf-8")


class FileEntry:
    __slots__ = ("rel_path", "src_path", "virtual_bytes", "size", "category", "mod_name", "sha256")

    def __init__(self, rel_path: str, src_path: Path | None, virtual_bytes: bytes | None,
                 size: int, category: str, mod_name: str = ""):
        self.rel_path = rel_path.replace("\\", "/")
        self.src_path = src_path
        self.virtual_bytes = virtual_bytes
        self.size = size
        self.category = category  # "stock" | "mo2" | "mod"
        self.mod_name = mod_name
        self.sha256 = ""


def collect_release_files(cfg: dict) -> tuple[list[FileEntry], dict]:
    mo2_dir = Path(cfg["mo2_dir"])
    sky_dir = Path(cfg["skyrim_dir"])
    profile = cfg["profile_name"]

    entries: list[FileEntry] = []
    stats = {
        "stock_files": 0, "stock_bytes": 0,
        "mo2_files": 0, "mo2_bytes": 0,
        "mods_count": 0, "mods_disabled": 0, "mods_files": 0, "mods_bytes": 0,
        "skipped_files": 0,
    }

    # 1. STOCK GAME (Skyrim SE 1.7.104 + SKSE64 + steam_appid.txt)
    for item in sorted(sky_dir.iterdir()):
        if item.is_file() and item.name.lower() in STOCK_ROOT_WHITELIST:
            sz = item.stat().st_size
            entries.append(FileEntry(f"Stock Game/{item.name}", item, None, sz, "stock"))
            stats["stock_files"] += 1
            stats["stock_bytes"] += sz

    # Virtual steam_appid.txt (489830) so isolated Stock Game connects to user's Steam cleanly
    appid_bytes = b"489830\n"
    entries.append(FileEntry("Stock Game/steam_appid.txt", None, appid_bytes, len(appid_bytes), "stock"))
    stats["stock_files"] += 1
    stats["stock_bytes"] += len(appid_bytes)

    sky_sub = sky_dir / "Skyrim" / "SkyrimPrefs.ini"
    if sky_sub.is_file():
        sz = sky_sub.stat().st_size
        entries.append(FileEntry("Stock Game/Skyrim/SkyrimPrefs.ini", sky_sub, None, sz, "stock"))
        stats["stock_files"] += 1
        stats["stock_bytes"] += sz

    data_dir = sky_dir / "Data"
    for item in sorted(data_dir.iterdir()):
        if item.is_file() and item.suffix.lower() in STOCK_DATA_EXTS:
            sz = item.stat().st_size
            entries.append(FileEntry(f"Stock Game/Data/{item.name}", item, None, sz, "stock"))
            stats["stock_files"] += 1
            stats["stock_bytes"] += sz

    video_dir = data_dir / "Video"
    if video_dir.is_dir():
        for r, _, fs in os.walk(video_dir):
            for fn in sorted(fs):
                fp = Path(r) / fn
                rel = fp.relative_to(sky_dir).as_posix()
                sz = fp.stat().st_size
                entries.append(FileEntry(f"Stock Game/{rel}", fp, None, sz, "stock"))
                stats["stock_files"] += 1
                stats["stock_bytes"] += sz

    # 2. PORTABLE MO2 CORE
    for item in sorted(mo2_dir.iterdir()):
        low = item.name.lower()
        if item.is_dir():
            if low in MO2_ROOT_EXCLUDE_DIRS:
                continue
            for r, ds, fs in os.walk(item):
                ds[:] = [d for d in ds if d.lower() != ".git"]
                for fn in sorted(fs):
                    if fn.lower() in SKIP_FILE_NAMES or fn.lower().endswith(SKIP_FILE_SUFFIXES):
                        stats["skipped_files"] += 1
                        continue
                    fp = Path(r) / fn
                    rel = fp.relative_to(mo2_dir).as_posix()
                    sz = fp.stat().st_size
                    entries.append(FileEntry(f"MO2/{rel}", fp, None, sz, "mo2"))
                    stats["mo2_files"] += 1
                    stats["mo2_bytes"] += sz
        else:
            if low in MO2_ROOT_EXCLUDE_FILES or low.endswith(SKIP_FILE_SUFFIXES):
                continue
            sz = item.stat().st_size
            entries.append(FileEntry(f"MO2/{item.name}", item, None, sz, "mo2"))
            stats["mo2_files"] += 1
            stats["mo2_bytes"] += sz

    # Clean ModOrganizer.ini.template
    ini_tpl = generate_clean_mo2_ini_template(mo2_dir, profile)
    entries.append(FileEntry("MO2/ModOrganizer.ini.template", None, ini_tpl, len(ini_tpl), "mo2"))
    stats["mo2_files"] += 1
    stats["mo2_bytes"] += len(ini_tpl)

    # Profile Realism (excluding saves/)
    prof_dir = mo2_dir / "profiles" / profile
    for r, ds, fs in os.walk(prof_dir):
        ds[:] = [d for d in ds if d.lower() not in ("saves", ".git")]
        for fn in sorted(fs):
            if fn.lower() in SKIP_FILE_NAMES or fn.lower().endswith(SKIP_FILE_SUFFIXES):
                continue
            fp = Path(r) / fn
            rel = fp.relative_to(mo2_dir).as_posix()
            sz = fp.stat().st_size
            entries.append(FileEntry(f"MO2/{rel}", fp, None, sz, "mo2"))
            stats["mo2_files"] += 1
            stats["mo2_bytes"] += sz

    # Clean Overwrite (exclude ShaderCache & per-character runtime data)
    ow_dir = mo2_dir / "overwrite"
    if ow_dir.is_dir():
        for r, ds, fs in os.walk(ow_dir):
            rel_dir = Path(r).relative_to(ow_dir).as_posix().lower()
            if rel_dir != "." and any((rel_dir + "/").startswith(p) for p in OVERWRITE_EXCLUDE_PREFIXES):
                ds[:] = []
                continue
            ds[:] = [d for d in ds if d.lower() not in ("shadercache", ".git")]
            for fn in sorted(fs):
                fp = Path(r) / fn
                rel_ow = fp.relative_to(ow_dir).as_posix().lower()
                if any(rel_ow.startswith(p) or rel_ow == p for p in OVERWRITE_EXCLUDE_PREFIXES):
                    stats["skipped_files"] += 1
                    continue
                if fn.lower() in SKIP_FILE_NAMES or fn.lower().endswith(SKIP_FILE_SUFFIXES):
                    stats["skipped_files"] += 1
                    continue
                rel = fp.relative_to(mo2_dir).as_posix()
                sz = fp.stat().st_size
                entries.append(FileEntry(f"MO2/{rel}", fp, None, sz, "mo2"))
                stats["mo2_files"] += 1
                stats["mo2_bytes"] += sz

    # 3. ACTIVE MODS ONLY (+ in modlist.txt)
    active_mods, disabled_mods = read_active_mods(mo2_dir, profile)
    stats["mods_count"] = len(active_mods)
    stats["mods_disabled"] = len(disabled_mods)

    mods_root = mo2_dir / "mods"
    for mod in active_mods:
        mdir = mods_root / mod
        if not mdir.is_dir():
            print(f"  [WARN] Active mod folder missing: {mod}")
            continue
        for r, ds, fs in os.walk(mdir):
            ds[:] = [d for d in ds if d.lower() not in (".git", "__pycache__")]
            for fn in sorted(fs):
                low = fn.lower()
                if low in SKIP_FILE_NAMES or low.endswith(SKIP_FILE_SUFFIXES):
                    stats["skipped_files"] += 1
                    continue
                fp = Path(r) / fn
                rel = fp.relative_to(mo2_dir).as_posix()
                sz = fp.stat().st_size
                entries.append(FileEntry(f"MO2/{rel}", fp, None, sz, "mod", mod_name=mod))
                stats["mods_files"] += 1
                stats["mods_bytes"] += sz

    # Sort deterministically for clean manifests & reproducible builds
    entries.sort(key=lambda e: e.rel_path)
    return entries, stats


def compute_hashes_parallel(entries: list[FileEntry]) -> None:
    t0 = time.time()
    total_bytes = sum(e.size for e in entries)
    done_files = 0
    done_bytes = 0

    def _hash_one(e: FileEntry) -> tuple[FileEntry, str]:
        if e.virtual_bytes is not None:
            return e, sha256_bytes(e.virtual_bytes)
        return e, sha256_file(e.src_path)

    workers = min(16, max(4, (os.cpu_count() or 8)))
    print(f"Hashing {len(entries):,} files ({fmt_bytes(total_bytes)}) across {workers} threads...")
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
        for e, digest in ex.map(_hash_one, entries):
            e.sha256 = digest
            done_files += 1
            done_bytes += e.size
            if done_files % 5000 == 0 or done_files == len(entries):
                dt = max(0.01, time.time() - t0)
                spd = done_bytes / dt / (1024 * 1024)
                pct = done_bytes * 100.0 / max(1, total_bytes)
                print(f"  [{pct:5.1f}%] {done_files:,}/{len(entries):,} files ({spd:.0f} MB/s)")


def write_tar_zst(out_path: Path, entries: list[FileEntry], level: int, extra_virtual: list[tuple[str, bytes]] | None = None) -> int:
    t0 = time.time()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    raw_total = sum(e.size for e in entries) + sum(len(b) for _, b in (extra_virtual or []))
    print(f"Packing {out_path.name} ({len(entries):,} files, {fmt_bytes(raw_total)} raw, zstd lvl {level})...")

    # Multi-threaded native Python 3.14 zstd compression!
    options = {
        zstd.CompressionParameter.compression_level: level,
        zstd.CompressionParameter.nb_workers: min(12, max(2, (os.cpu_count() or 8) - 2)),
    }
    with zstd.open(out_path, "wb", options=options) as zf:
        with tarfile.open(fileobj=zf, mode="w|", format=tarfile.PAX_FORMAT) as tf:
            for idx, e in enumerate(entries, 1):
                if e.virtual_bytes is not None:
                    ti = tarfile.TarInfo(name=e.rel_path)
                    ti.size = len(e.virtual_bytes)
                    ti.mtime = int(time.time())
                    ti.mode = 0o644
                    tf.addfile(ti, io.BytesIO(e.virtual_bytes))
                else:
                    tf.add(e.src_path, arcname=e.rel_path, recursive=False)
                if idx % 10000 == 0:
                    print(f"    packed {idx:,}/{len(entries):,} files...")
            for vname, vbytes in (extra_virtual or []):
                ti = tarfile.TarInfo(name=vname)
                ti.size = len(vbytes)
                ti.mtime = int(time.time())
                ti.mode = 0o644
                tf.addfile(ti, io.BytesIO(vbytes))

    comp_sz = out_path.stat().st_size
    ratio = (comp_sz * 100.0 / raw_total) if raw_total else 0.0
    print(f"  -> Done {out_path.name}: {fmt_bytes(comp_sz)} ({ratio:.1f}% of raw) in {time.time() - t0:.1f}s")
    return comp_sz


def save_manifest_zst(path: Path, manifest: dict) -> int:
    raw = json.dumps(manifest, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    comp = zstd.compress(raw, level=12)
    path.write_bytes(comp)
    return len(comp)


def load_manifest_zst(path: Path) -> dict:
    raw = zstd.decompress(path.read_bytes())
    return json.loads(raw.decode("utf-8"))


# =============================================================================
# PURE-PYTHON BEP-3 TORRENT GENERATOR (ZERO EXTERNAL DEPS!)
# =============================================================================
def bencode(obj) -> bytes:
    if isinstance(obj, int):
        return f"i{obj}e".encode("ascii")
    if isinstance(obj, bytes):
        return f"{len(obj)}:".encode("ascii") + obj
    if isinstance(obj, str):
        b = obj.encode("utf-8")
        return f"{len(b)}:".encode("ascii") + b
    if isinstance(obj, list):
        return b"l" + b"".join(bencode(x) for x in obj) + b"e"
    if isinstance(obj, dict):
        items = sorted(
            ((k.encode("utf-8") if isinstance(k, str) else k), v)
            for k, v in obj.items()
        )
        return b"d" + b"".join(bencode(k) + bencode(v) for k, v in items) + b"e"
    raise TypeError(f"Unsupported bencode type: {type(obj)}")


def create_torrent(folder: Path, out_torrent: Path, trackers: list[str], piece_size_mb: int = 16) -> tuple[str, str]:
    """Creates a clean multi-file v1 .torrent for all files directly inside `folder`."""
    piece_len = piece_size_mb * 1024 * 1024
    files_list = sorted(
        [p for p in folder.iterdir() if p.is_file() and not p.name.endswith(".torrent")],
        key=lambda p: p.name,
    )
    total_sz = sum(p.stat().st_size for p in files_list)
    print(f"Generating torrent for {folder.name} ({len(files_list)} files, {fmt_bytes(total_sz)}, piece={piece_size_mb} MB)...")

    pieces = bytearray()
    buf = bytearray()
    hashed = 0
    t0 = time.time()

    for fp in files_list:
        with open(fp, "rb") as f:
            while True:
                need = piece_len - len(buf)
                chunk = f.read(min(4 * 1024 * 1024, need))
                if not chunk:
                    break
                buf.extend(chunk)
                hashed += len(chunk)
                if len(buf) == piece_len:
                    pieces.extend(hashlib.sha1(buf).digest())
                    buf.clear()
                    if hashed % (512 * 1024 * 1024) < 4 * 1024 * 1024:
                        pct = hashed * 100.0 / max(1, total_sz)
                        print(f"  torrent piece hashing: {pct:5.1f}%")
    if buf:
        pieces.extend(hashlib.sha1(buf).digest())

    info = {
        "name": folder.name,
        "piece length": piece_len,
        "pieces": bytes(pieces),
        "files": [{"length": p.stat().st_size, "path": [p.name]} for p in files_list],
    }
    info_bencoded = bencode(info)
    infohash = hashlib.sha1(info_bencoded).hexdigest()

    torrent_dict = {
        "announce": trackers[0] if trackers else "",
        "announce-list": [[tr] for tr in trackers],
        "comment": "Kamen Modpack Portable All-in-One Base",
        "created by": "KamenModpack ReleaseTool 1.0",
        "creation date": int(time.time()),
        "info": info,
    }
    out_torrent.write_bytes(bencode(torrent_dict))

    tr_params = "".join(f"&tr={urllib.parse.quote(tr, safe='')}" for tr in trackers)
    magnet = f"magnet:?xt=urn:btih:{infohash}&dn={urllib.parse.quote(folder.name)}{tr_params}"
    print(f"  -> Torrent written: {out_torrent} ({fmt_bytes(out_torrent.stat().st_size)}) in {time.time() - t0:.1f}s")
    print(f"  -> InfoHash: {infohash}")
    return infohash, magnet


# =============================================================================
# SUBCOMMANDS
# =============================================================================
def cmd_audit(cfg: dict) -> None:
    entries, stats = collect_release_files(cfg)
    total_bytes = stats["stock_bytes"] + stats["mo2_bytes"] + stats["mods_bytes"]
    print("\n================ KAMEN MODPACK RELEASE AUDIT ================")
    print(f"  Stock Game (1.7.104 + SKSE): {stats['stock_files']:6,} files | {fmt_bytes(stats['stock_bytes']):>10}")
    print(f"  MO2 Core + Profile + Config: {stats['mo2_files']:6,} files | {fmt_bytes(stats['mo2_bytes']):>10}")
    print(f"  Active Mods ({stats['mods_count']:3d} enabled):  {stats['mods_files']:6,} files | {fmt_bytes(stats['mods_bytes']):>10}")
    print(f"  Disabled mods skipped:       {stats['mods_disabled']:6d} mods")
    print(f"  Excluded cache/log files:    {stats['skipped_files']:6,} files")
    print("  -----------------------------------------------------------")
    print(f"  TOTAL CLEAN RELEASE:         {len(entries):6,} files | {fmt_bytes(total_bytes):>10}")
    print(f"  Est. compressed (zstd):      ~{fmt_bytes(int(total_bytes * 0.68))}")
    print("=============================================================\n")


def cmd_build_base(cfg: dict, version: str, notes: str) -> None:
    releases_dir = Path(cfg["releases_dir"])
    out_dir = releases_dir / f"v{version}"
    torrent_payload_dir = out_dir / f"KamenModpack_v{version}"
    torrent_payload_dir.mkdir(parents=True, exist_ok=True)

    entries, stats = collect_release_files(cfg)
    compute_hashes_parallel(entries)

    # Split entries into logical packs:
    # 01_stock_game, 02_mo2_core, 03_mods_part1..N (~16 GB raw each -> ~10-12 GB compressed each)
    stock_entries = [e for e in entries if e.category == "stock"]
    mo2_entries = [e for e in entries if e.category == "mo2"]
    mod_entries = [e for e in entries if e.category == "mod"]

    # Group mod files by mod_name so a single mod is never torn awkwardly if possible
    mods_by_name: dict[str, list[FileEntry]] = {}
    for e in mod_entries:
        mods_by_name.setdefault(e.mod_name, []).append(e)

    target_chunk_bytes = int(cfg.get("mods_chunk_target_gb", 16.0) * (1024 ** 3))
    mod_chunks: list[list[FileEntry]] = []
    cur_chunk: list[FileEntry] = []
    cur_sz = 0
    for mname, mfiles in mods_by_name.items():
        msz = sum(x.size for x in mfiles)
        if cur_chunk and cur_sz + msz > target_chunk_bytes:
            mod_chunks.append(cur_chunk)
            cur_chunk = []
            cur_sz = 0
        cur_chunk.extend(mfiles)
        cur_sz += msz
    if cur_chunk:
        mod_chunks.append(cur_chunk)

    zstd_lvl = int(cfg.get("zstd_level_base", 5))
    pack_specs = [
        ("01_stock_game.tar.zst", stock_entries),
        ("02_mo2_core.tar.zst", mo2_entries),
    ]
    for i, chunk in enumerate(mod_chunks, 1):
        pack_specs.append((f"{i + 2:02d}_mods_part{i}.tar.zst", chunk))

    packs_meta = []
    for pname, pentries in pack_specs:
        pfile = torrent_payload_dir / pname
        comp_sz = write_tar_zst(pfile, pentries, zstd_lvl)
        packs_meta.append({
            "filename": pname,
            "compressed_size": comp_sz,
            "uncompressed_size": sum(x.size for x in pentries),
            "file_count": len(pentries),
            "sha256": sha256_file(pfile),
        })

    # Write manifest.json.zst (both inside torrent payload AND release root for GitHub)
    manifest = {
        "schema_version": 1,
        "modpack_name": cfg["modpack_name"],
        "version": version,
        "created_at": datetime.now(timezone.utc).isoformat(),
        "total_files": len(entries),
        "total_bytes": sum(e.size for e in entries),
        "preserved_paths": cfg["preserved_paths"],
        "files": {e.rel_path: [e.size, e.sha256] for e in entries},
    }
    man_in_torrent = torrent_payload_dir / "manifest.json.zst"
    man_root = out_dir / "manifest.json.zst"
    save_manifest_zst(man_in_torrent, manifest)
    shutil.copy2(man_in_torrent, man_root)

    # Generate .torrent + magnet URI
    torrent_path = out_dir / f"KamenModpack_v{version}.torrent"
    infohash, magnet = create_torrent(
        torrent_payload_dir,
        torrent_path,
        cfg.get("trackers", []),
        piece_size_mb=int(cfg.get("torrent_piece_size_mb", 16)),
    )

    # Auto-detect launcher exe SHA-256 if compiled in ../dist/KamenModpackLauncher.exe
    dist_exe = SCRIPT_DIR.parent / "dist" / "KamenModpackLauncher.exe"
    launcher_sha = sha256_file(dist_exe) if dist_exe.is_file() else ""

    # Generate latest.json for GitHub Releases
    repo = cfg["github_repo"]
    dl_base = f"https://github.com/{repo}/releases/download/v{version}"
    latest = {
        "schema_version": 1,
        "modpack_name": cfg["modpack_name"],
        "latest_version": version,
        "base_version": version,
        "updated_at": datetime.now(timezone.utc).isoformat(),
        "launcher": {
            "version": "1.0.0",
            "url": f"https://github.com/{repo}/releases/latest/download/KamenModpackLauncher.exe",
            "sha256": launcher_sha
        },
        "base": {
            "version": version,
            "folder_name": torrent_payload_dir.name,
            "infohash": infohash,
            "magnet": magnet,
            "torrent_url": f"{dl_base}/{torrent_path.name}",
            "total_download_bytes": sum(p["compressed_size"] for p in packs_meta),
            "total_installed_bytes": manifest["total_bytes"],
            "packs": packs_meta,
        },
        "manifest_url": f"{dl_base}/manifest.json.zst",
        "patches": [],
        "changelog": [
            {
                "version": version,
                "date": datetime.now(timezone.utc).strftime("%Y-%m-%d"),
                "notes": notes or "Первый релиз Kamen Modpack.",
            }
        ],
    }
    latest_path = out_dir / "latest.json"
    latest_path.write_text(json.dumps(latest, ensure_ascii=False, indent=2), encoding="utf-8")

    print("\n================ BASE RELEASE READY ================")
    print(f"  Output folder:   {out_dir}")
    print(f"  Seed folder:     {torrent_payload_dir}  (add {torrent_path.name} in qBittorrent -> point to {out_dir}!)")
    print(f"  Upload to GitHub Release tag 'v{version}':")
    print(f"    1. {latest_path.name}")
    print(f"    2. {man_root.name}")
    print(f"    3. {torrent_path.name}")
    print(f"    4. KamenModpackLauncher.exe")
    print("====================================================\n")


def cmd_build_patch(cfg: dict, version: str, prev_version: str, notes: str) -> None:
    releases_dir = Path(cfg["releases_dir"])
    prev_dir = releases_dir / f"v{prev_version}"
    prev_man_path = prev_dir / "manifest.json.zst"
    prev_latest_path = prev_dir / "latest.json"

    if not prev_man_path.exists():
        raise FileNotFoundError(f"Previous manifest not found: {prev_man_path}")
    if not prev_latest_path.exists():
        raise FileNotFoundError(f"Previous latest.json not found: {prev_latest_path}")

    prev_manifest = load_manifest_zst(prev_man_path)
    prev_files: dict[str, list] = prev_manifest["files"]
    prev_latest = json.loads(prev_latest_path.read_text(encoding="utf-8"))

    entries, _ = collect_release_files(cfg)
    compute_hashes_parallel(entries)

    cur_map = {e.rel_path: e for e in entries}
    changed: list[FileEntry] = []
    for e in entries:
        old = prev_files.get(e.rel_path)
        if old is None or old[0] != e.size or old[1] != e.sha256:
            changed.append(e)

    deleted = sorted(p for p in prev_files.keys() if p not in cur_map)

    print(f"\nDiff v{prev_version} -> v{version}:")
    print(f"  Changed/Added files: {len(changed):,} ({fmt_bytes(sum(e.size for e in changed))})")
    print(f"  Deleted files:       {len(deleted):,}")
    if not changed and not deleted:
        print("  No differences detected! Nothing to build.")
        return

    out_dir = releases_dir / f"v{version}"
    out_dir.mkdir(parents=True, exist_ok=True)

    patch_name = f"patch_v{prev_version}_to_v{version}.tar.zst"
    patch_path = out_dir / patch_name
    deleted_json = json.dumps({"deleted": deleted}, ensure_ascii=False, indent=2).encode("utf-8")

    comp_sz = write_tar_zst(
        patch_path,
        changed,
        level=int(cfg.get("zstd_level_patch", 11)),
        extra_virtual=[("__kamen_deleted__.json", deleted_json)],
    )
    patch_sha = sha256_file(patch_path)

    # Save new manifest.json.zst
    new_manifest = {
        "schema_version": 1,
        "modpack_name": cfg["modpack_name"],
        "version": version,
        "created_at": datetime.now(timezone.utc).isoformat(),
        "total_files": len(entries),
        "total_bytes": sum(e.size for e in entries),
        "preserved_paths": cfg["preserved_paths"],
        "files": {e.rel_path: [e.size, e.sha256] for e in entries},
    }
    man_path = out_dir / "manifest.json.zst"
    save_manifest_zst(man_path, new_manifest)

    # Update latest.json preserving base info and appending the new patch step
    repo = cfg["github_repo"]
    dl_base = f"https://github.com/{repo}/releases/download/v{version}"
    latest = dict(prev_latest)
    latest["latest_version"] = version
    latest["updated_at"] = datetime.now(timezone.utc).isoformat()
    latest["manifest_url"] = f"{dl_base}/manifest.json.zst"
    patches = list(latest.get("patches", []))
    patches.append({
        "from_version": prev_version,
        "to_version": version,
        "filename": patch_name,
        "url": f"{dl_base}/{patch_name}",
        "compressed_size": comp_sz,
        "uncompressed_size": sum(e.size for e in changed),
        "changed_files": len(changed),
        "deleted_files": len(deleted),
        "sha256": patch_sha,
    })
    latest["patches"] = patches
    changelog = list(latest.get("changelog", []))
    changelog.insert(0, {
        "version": version,
        "date": datetime.now(timezone.utc).strftime("%Y-%m-%d"),
        "notes": notes or f"Обновление до версии {version}.",
    })
    latest["changelog"] = changelog[:30]

    latest_path = out_dir / "latest.json"
    latest_path.write_text(json.dumps(latest, ensure_ascii=False, indent=2), encoding="utf-8")

    print("\n================ DELTA PATCH READY ================")
    print(f"  Patch archive: {patch_path} ({fmt_bytes(comp_sz)})")
    print(f"  Upload to GitHub Release tag 'v{version}' (mark as Latest Release!):")
    print(f"    1. {patch_name}")
    print(f"    2. manifest.json.zst")
    print(f"    3. latest.json")
    print("===================================================\n")


def cmd_verify(install_dir: Path, manifest_path: Path) -> None:
    man = load_manifest_zst(manifest_path)
    preserved = [p.lower() for p in man.get("preserved_paths", [])]
    files = man["files"]

    def is_preserved(rel: str) -> bool:
        low = rel.lower()
        return any(low == p or low.startswith(p) for p in preserved)

    missing, bad = [], []
    checked = 0
    for rel, (sz, expected_sha) in files.items():
        if is_preserved(rel):
            continue
        fp = install_dir / rel
        if not fp.is_file():
            missing.append(rel)
            continue
        if fp.stat().st_size != sz or sha256_file(fp) != expected_sha:
            bad.append(rel)
        checked += 1
        if checked % 5000 == 0:
            print(f"  verified {checked:,}/{len(files):,}...")
    print(f"Verify complete: checked={checked:,}, missing={len(missing)}, corrupted={len(bad)}")
    for p in (missing + bad)[:20]:
        print("  ISSUE:", p)


def main():
    ap = argparse.ArgumentParser(description="Kamen Modpack Release & Delta-Patch Builder")
    ap.add_argument("--config", type=Path, default=DEFAULT_CONFIG)
    sub = ap.add_subparsers(dest="cmd", required=True)

    sub.add_parser("audit", help="Dry-run audit of clean release files & sizes")

    p_base = sub.add_parser("build-base", help="Build full All-in-One portable base + .torrent + manifest")
    p_base.add_argument("--version", default="1.0.0")
    p_base.add_argument("--notes", default="Первый релиз Kamen Modpack.")

    p_patch = sub.add_parser("build-patch", help="Build tiny delta patch vs previous release manifest")
    p_patch.add_argument("--version", required=True)
    p_patch.add_argument("--prev", required=True)
    p_patch.add_argument("--notes", default="")

    p_ver = sub.add_parser("verify", help="Verify an installed directory against manifest.json.zst")
    p_ver.add_argument("install_dir", type=Path)
    p_ver.add_argument("--manifest", type=Path, required=True)

    args = ap.parse_args()
    cfg = load_config(args.config)

    if args.cmd == "audit":
        cmd_audit(cfg)
    elif args.cmd == "build-base":
        cmd_build_base(cfg, args.version, args.notes)
    elif args.cmd == "build-patch":
        cmd_build_patch(cfg, args.version, args.prev, args.notes)
    elif args.cmd == "verify":
        cmd_verify(args.install_dir, args.manifest)


if __name__ == "__main__":
    main()
