use crate::fs_utils::get_primary_screen_resolution;
use anyhow::{anyhow, Context, Result};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Generates portable MO2/ModOrganizer.ini from template, patches player's native screen
/// resolution into SkyrimPrefs.ini (only if first install or requested), and guarantees
/// Stock Game/steam_appid.txt exists.
pub fn post_install_configure(install_dir: &Path, patch_resolution: bool) -> Result<()> {
    let mo2_dir = install_dir.join("MO2");
    let tpl_path = mo2_dir.join("ModOrganizer.ini.template");
    let ini_path = mo2_dir.join("ModOrganizer.ini");

    let abs_dir = fs::canonicalize(install_dir)
        .unwrap_or_else(|_| install_dir.to_path_buf());
    // Strip Windows extended path prefix \\?\ if canonicalize added it
    let clean_str = abs_dir
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .trim_end_matches(['\\', '/'])
        .to_string();

    let esc_dir = clean_str.replace('\\', "\\\\");
    let fwd_dir = clean_str.replace('\\', "/");

    if tpl_path.is_file() {
        let tpl = fs::read_to_string(&tpl_path)
            .with_context(|| format!("Cannot read {}", tpl_path.display()))?;
        let rendered = tpl
            .replace("{{INSTALL_DIR_ESC}}", &esc_dir)
            .replace("{{INSTALL_DIR_FWD}}", &fwd_dir)
            .replace("{{INSTALL_DIR}}", &clean_str);
        fs::write(&ini_path, rendered)
            .with_context(|| format!("Cannot write {}", ini_path.display()))?;
    }

    // Ensure Steam AppID 489830 is present inside Stock Game so Steamworks initializes cleanly
    let stock_dir = install_dir.join("Stock Game");
    if stock_dir.is_dir() {
        let appid = stock_dir.join("steam_appid.txt");
        if !appid.exists() {
            let _ = fs::write(appid, "489830\n");
        }
    }

    // Ensure profiles/Realism/saves and overwrite exist
    let _ = fs::create_dir_all(mo2_dir.join("profiles").join("Realism").join("saves"));
    let _ = fs::create_dir_all(mo2_dir.join("overwrite"));

    // Auto-patch player's actual native monitor resolution in skyrimprefs.ini
    if patch_resolution {
        let prefs_path = mo2_dir
            .join("profiles")
            .join("Realism")
            .join("skyrimprefs.ini");
        if prefs_path.is_file() {
            let (sw, sh) = get_primary_screen_resolution();
            if let Ok(content) = fs::read_to_string(&prefs_path) {
                let mut out = Vec::new();
                let mut found_w = false;
                let mut found_h = false;
                for line in content.lines() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("iSize W=") {
                        out.push(format!("iSize W={}", sw));
                        found_w = true;
                    } else if trimmed.starts_with("iSize H=") {
                        out.push(format!("iSize H={}", sh));
                        found_h = true;
                    } else {
                        out.push(line.to_string());
                    }
                }
                if found_w || found_h {
                    let _ = fs::write(&prefs_path, out.join("\r\n") + "\r\n");
                }
            }
        }
    }

    Ok(())
}

pub fn launch_skyrim_skse(install_dir: &Path) -> Result<()> {
    let mo2_exe = install_dir.join("MO2").join("ModOrganizer.exe");
    if !mo2_exe.is_file() {
        return Err(anyhow!(
            "Не найден ModOrganizer.exe в {}. Сначала установите сборку.",
            mo2_exe.display()
        ));
    }
    // Ensure ModOrganizer.ini exists before launch
    if !install_dir.join("MO2").join("ModOrganizer.ini").is_file() {
        post_install_configure(install_dir, false)?;
    }

    Command::new(&mo2_exe)
        .current_dir(install_dir.join("MO2"))
        .arg("moshortcut://:SKSE")
        .spawn()
        .with_context(|| format!("Не удалось запустить {}", mo2_exe.display()))?;
    Ok(())
}

pub fn launch_mo2_gui(install_dir: &Path) -> Result<()> {
    let mo2_exe = install_dir.join("MO2").join("ModOrganizer.exe");
    if !mo2_exe.is_file() {
        return Err(anyhow!("ModOrganizer.exe не найден — сборка ещё не установлена."));
    }
    if !install_dir.join("MO2").join("ModOrganizer.ini").is_file() {
        post_install_configure(install_dir, false)?;
    }
    Command::new(&mo2_exe)
        .current_dir(install_dir.join("MO2"))
        .spawn()
        .context("Не удалось открыть Mod Organizer 2")?;
    Ok(())
}

pub fn open_in_explorer(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err(anyhow!("Папка пока не создана: {}", path.display()));
    }
    Command::new("explorer")
        .arg(path)
        .spawn()
        .context("Не удалось открыть Проводник")?;
    Ok(())
}
