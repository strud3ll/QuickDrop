use crate::win_integration::{local_appdata_dir, show_toast_notification};
use futures_util::StreamExt;
use serde::Deserialize;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/strud3ll/QuickDrop/releases/latest";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches('v').trim_start_matches('V');
    let core = clean.split('-').next().unwrap_or(clean);
    let mut parts = core.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

pub async fn check_and_apply_update() {
    show_toast_notification("QuickDrop", "Проверка обновлений...");

    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent("QuickDrop-PC")
        .timeout(std::time::Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            show_toast_notification(
                "QuickDrop — Ошибка",
                &format!("Не удалось инициализировать HTTP-клиент: {}", e),
            );
            return;
        }
    };

    let release: GitHubRelease = match client
        .get(GITHUB_LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json::<GitHubRelease>().await {
            Ok(rel) => rel,
            Err(e) => {
                show_toast_notification(
                    "QuickDrop — Ошибка обновления",
                    &format!("Ошибка разбора ответа GitHub: {}", e),
                );
                return;
            }
        },
        Ok(r) => {
            show_toast_notification(
                "QuickDrop — Ошибка обновления",
                &format!("GitHub вернул код {}", r.status().as_u16()),
            );
            return;
        }
        Err(e) => {
            show_toast_notification(
                "QuickDrop — Ошибка сети",
                &format!("Не удалось связаться с GitHub: {}", e),
            );
            return;
        }
    };

    let remote_ver = release.tag_name.trim().trim_start_matches('v').trim_start_matches('V');
    if parse_semver(remote_ver) <= parse_semver(CURRENT_VERSION) {
        show_toast_notification(
            "QuickDrop обновлён",
            &format!("У вас установлена последняя версия v{}.", CURRENT_VERSION),
        );
        return;
    }

    let Some(exe_asset) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("QuickDrop.exe"))
    else {
        show_toast_notification(
            "QuickDrop — Обновление",
            "В релизе на GitHub не найден файл QuickDrop.exe.",
        );
        return;
    };

    show_toast_notification(
        &format!("Доступно обновление QuickDrop v{}", remote_ver),
        "Скачиваю новую версию...",
    );

    let temp_exe = std::env::temp_dir().join("QuickDrop_update.exe");
    let dl_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent("QuickDrop-PC")
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .unwrap_or(client);

    let resp = match dl_client.get(&exe_asset.browser_download_url).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => {
            show_toast_notification("QuickDrop — Ошибка", "Не удалось скачать QuickDrop.exe.");
            return;
        }
    };

    let Ok(mut out_file) = tokio::fs::File::create(&temp_exe).await else {
        return;
    };
    let mut stream = resp.bytes_stream();
    let mut first_two = [0u8; 2];
    let mut header_read = 0usize;

    while let Some(chunk_res) = stream.next().await {
        let Ok(chunk) = chunk_res else {
            show_toast_notification("QuickDrop — Ошибка", "Загрузка обновления прервалась.");
            return;
        };
        if header_read < 2 {
            for &b in chunk.iter() {
                if header_read < 2 {
                    first_two[header_read] = b;
                    header_read += 1;
                }
            }
        }
        if out_file.write_all(&chunk).await.is_err() {
            return;
        }
    }
    let _ = out_file.flush().await;
    drop(out_file);

    // Verify valid Windows PE executable ("MZ")
    if first_two != *b"MZ" {
        let _ = std::fs::remove_file(&temp_exe);
        show_toast_notification(
            "QuickDrop — Ошибка",
            "Скачанный файл повреждён (не является .exe).",
        );
        return;
    }

    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    launch_self_replace_and_exit(&current_exe, &temp_exe);
}

fn launch_self_replace_and_exit(current_exe: &PathBuf, new_exe: &PathBuf) {
    let script_path = std::env::temp_dir().join("quickdrop_updater.bat");
    let local_exe = local_appdata_dir().join("QuickDrop.exe");
    let current_str = current_exe.to_string_lossy();
    let local_str = local_exe.to_string_lossy();
    let new_str = new_exe.to_string_lossy();

    let script = format!(
        "@echo off\r\n\
         setlocal\r\n\
         timeout /t 2 /nobreak >nul\r\n\
         taskkill /F /IM QuickDrop.exe >nul 2>&1\r\n\
         for /L %%i in (1,1,10) do (\r\n\
           copy /y \"{new}\" \"{cur}\" >nul 2>&1\r\n\
           if not errorlevel 1 goto :sync_local\r\n\
           timeout /t 1 /nobreak >nul\r\n\
         )\r\n\
         :sync_local\r\n\
         if /I not \"{cur}\"==\"{loc}\" (\r\n\
           copy /y \"{new}\" \"{loc}\" >nul 2>&1\r\n\
         )\r\n\
         del /f /q \"{new}\" >nul 2>&1\r\n\
         start \"\" \"{cur}\"\r\n\
         del /f /q \"%~f0\" >nul 2>&1\r\n",
        new = new_str,
        cur = current_str,
        loc = local_str
    );

    if std::fs::write(&script_path, script).is_ok() {
        let _ = std::process::Command::new("cmd.exe")
            .args(["/C", &script_path.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        std::process::exit(0);
    }
}
