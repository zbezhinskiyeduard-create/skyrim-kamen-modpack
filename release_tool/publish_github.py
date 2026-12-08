#!/usr/bin/env python3
"""
Automated GitHub Release Publisher for Kamen Modpack (pure Python stdlib, zero pip deps!)
Reads auth token from:
  1. --token <PAT> or GITHUB_TOKEN environment variable
  2. Automatic Git Credential Manager lookup (`git credential fill` for https://github.com)

Usage:
  python publish_github.py --version 1.0.0 --with-launcher
  python publish_github.py --version 1.0.1
"""

import argparse
import json
import os
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
CONFIG_PATH = SCRIPT_DIR / "config.json"


def get_token_from_git_credential(username: str = "") -> str | None:
    try:
        env = dict(os.environ)
        env["GCM_INTERACTIVE"] = "never"
        req_lines = ["protocol=https", "host=github.com"]
        if username:
            req_lines.append(f"username={username}")
        req_str = "\n".join(req_lines) + "\n\n"
        proc = subprocess.run(
            ["git", "credential", "fill"],
            input=req_str,
            text=True,
            capture_output=True,
            env=env,
            timeout=10,
        )
        if proc.returncode == 0:
            for line in proc.stdout.splitlines():
                if line.startswith("password="):
                    pw = line.split("=", 1)[1].strip()
                    if pw:
                        return pw
    except Exception:
        pass
    return None


def gh_api(method: str, url: str, token: str, data: bytes | None = None, content_type: str = "application/json") -> dict:
    headers = {
        "Authorization": f"Bearer {token}",
        "Accept": "application/vnd.github+json",
        "User-Agent": "KamenModpackPublisher/1.0",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if data is not None:
        headers["Content-Type"] = content_type
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=300) as resp:
            raw = resp.read()
            return json.loads(raw.decode("utf-8")) if raw else {}
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", errors="replace")
        raise RuntimeError(f"GitHub API {method} {url} -> HTTP {e.code}: {body[:500]}") from e


def upload_asset(upload_url_template: str, token: str, file_path: Path, existing_assets: list[dict], repo: str) -> None:
    name = file_path.name
    # Delete existing asset with same name so re-uploading is idempotent
    for a in existing_assets:
        if a.get("name") == name:
            print(f"  Replacing existing asset: {name}")
            gh_api("DELETE", f"https://api.github.com/repos/{repo}/releases/assets/{a['id']}", token)

    base_upload = upload_url_template.split("{")[0]
    url = f"{base_upload}?name={urllib.parse.quote(name)}"
    data = file_path.read_bytes()
    mb = len(data) / (1024 * 1024)
    print(f"  Uploading {name} ({mb:.2f} MB)...")
    gh_api("POST", url, token, data=data, content_type="application/octet-stream")
    print(f"    -> Uploaded {name} OK!")


def main():
    ap = argparse.ArgumentParser(description="Publish Kamen Modpack release assets to GitHub Releases")
    ap.add_argument("--version", required=True, help="Release version, e.g. 1.0.0 or 1.0.1")
    ap.add_argument("--with-launcher", action="store_true", help="Also upload dist/KamenModpackLauncher.exe")
    ap.add_argument("--token", default="", help="GitHub Personal Access Token (or set GITHUB_TOKEN env)")
    args = ap.parse_args()

    cfg = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
    repo = cfg["github_repo"]
    rel_dir = Path(cfg["releases_dir"]) / f"v{args.version}"
    if not rel_dir.is_dir():
        raise FileNotFoundError(f"Release directory not found: {rel_dir}")

    repo_owner = repo.split("/")[0] if "/" in repo else ""
    token = args.token.strip() or os.environ.get("GITHUB_TOKEN", "").strip() or (get_token_from_git_credential(repo_owner) or "")
    if not token:
        print("ERROR: No GitHub token found! Set GITHUB_TOKEN env var, pass --token, or sign in via Git Credential Manager.")
        sys.exit(1)

    latest_json_path = rel_dir / "latest.json"
    notes = f"Kamen Modpack v{args.version}"
    if latest_json_path.is_file():
        lj = json.loads(latest_json_path.read_text(encoding="utf-8"))
        for entry in lj.get("changelog", []):
            if entry.get("version") == args.version and entry.get("notes"):
                notes = entry["notes"]
                break

    tag = f"v{args.version}"
    print(f"Publishing release {tag} to {repo}...")

    # Get or create release for tag
    release = None
    try:
        release = gh_api("GET", f"https://api.github.com/repos/{repo}/releases/tags/{tag}", token)
        print(f"  Found existing release id={release['id']} for {tag}")
    except RuntimeError as e:
        if "HTTP 404" not in str(e):
            raise

    if release is None:
        payload = json.dumps({
            "tag_name": tag,
            "target_commitish": "main",
            "name": f"Kamen Modpack {tag}",
            "body": notes,
            "draft": False,
            "prerelease": False,
            "make_latest": "true",
        }).encode("utf-8")
        release = gh_api("POST", f"https://api.github.com/repos/{repo}/releases", token, data=payload)
        print(f"  Created GitHub Release {tag} (id={release['id']})")

    existing_assets = release.get("assets", [])
    upload_tmpl = release["upload_url"]

    files_to_upload: list[Path] = []
    for name in ("latest.json", "manifest.json.zst"):
        p = rel_dir / name
        if p.is_file():
            files_to_upload.append(p)
    for p in sorted(rel_dir.glob("*.torrent")):
        files_to_upload.append(p)
    for p in sorted(rel_dir.glob("patch_*.tar.zst")):
        files_to_upload.append(p)

    if args.with_launcher:
        exe = SCRIPT_DIR.parent / "dist" / "KamenModpackLauncher.exe"
        if not exe.is_file():
            raise FileNotFoundError(f"Launcher exe not found: {exe}")
        files_to_upload.append(exe)

    for fp in files_to_upload:
        upload_asset(upload_tmpl, token, fp, existing_assets, repo)

    print(f"\nDONE! Release {tag} is LIVE at: https://github.com/{repo}/releases/tag/{tag}")


if __name__ == "__main__":
    main()
