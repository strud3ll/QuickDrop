use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::{
    SHChangeNotify, ShellExecuteW, Shell_NotifyIconW, NIF_INFO, NIIF_USER, NOTIFYICONDATAW,
    NOTIFYICONDATAW_0, NIM_MODIFY, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, SW_SHOWNORMAL,
};

const EMBEDDED_ICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");
const APP_AUMID: &str = "QuickDrop.App";

pub fn local_appdata_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let dir = base.join("QuickDrop");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn current_exe_str() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "QuickDrop.exe".to_string())
}

fn set_reg_sz(subkey: &str, value_name: Option<&str>, data: &str) -> bool {
    unsafe {
        let subkey_w = to_wide(subkey);
        let mut hkey: HKEY = null_mut();
        let res = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            null(),
            &mut hkey,
            null_mut(),
        );
        if res != 0 {
            return false;
        }
        let val_w = value_name.map(to_wide);
        let val_ptr = val_w.as_ref().map(|v| v.as_ptr()).unwrap_or(null());
        let data_w = to_wide(data);
        let byte_len = (data_w.len() * 2) as u32;
        let ok = RegSetValueExW(
            hkey,
            val_ptr,
            0,
            REG_SZ,
            data_w.as_ptr() as *const u8,
            byte_len,
        ) == 0;
        RegCloseKey(hkey);
        ok
    }
}

/// Copies QuickDrop.exe and icon.ico to `%LocalAppData%\QuickDrop\`, registers the Windows 11
/// Toast AUMID, registers "Отправить через QuickDrop" in Explorer with our embedded icon,
/// and notifies Windows Explorer via `SHChangeNotify`.
pub fn register_explorer_context_menu() {
    let local_dir = local_appdata_dir();
    let local_ico = local_dir.join("icon.ico");
    let local_exe = local_dir.join("QuickDrop.exe");

    let _ = std::fs::write(&local_ico, EMBEDDED_ICON_ICO);

    if let Ok(cur_exe) = std::env::current_exe() {
        let same_path = cur_exe
            .to_string_lossy()
            .eq_ignore_ascii_case(&local_exe.to_string_lossy());
        if !same_path {
            let _ = std::fs::copy(&cur_exe, &local_exe);
        }
    }

    let exe_for_reg = if local_exe.exists() {
        local_exe.to_string_lossy().to_string()
    } else {
        current_exe_str()
    };

    // Register AppUserModelId so Windows 11 Action Center always displays QuickDrop Toasts with our icon
    let aumid_key = format!(r"Software\Classes\AppUserModelId\{}", APP_AUMID);
    set_reg_sz(&aumid_key, Some("DisplayName"), "QuickDrop");
    set_reg_sz(&aumid_key, Some("IconUri"), &local_ico.to_string_lossy());
    set_reg_sz(&aumid_key, Some("IconBackgroundColor"), "FF2563EB");

    let icon_val = local_ico.to_string_lossy().to_string();
    let cmd_val = format!("\"{}\" --send \"%1\"", exe_for_reg);

    // For all files
    set_reg_sz(
        r"Software\Classes\*\shell\QuickDrop",
        None,
        "Отправить через QuickDrop",
    );
    set_reg_sz(r"Software\Classes\*\shell\QuickDrop", Some("Icon"), &icon_val);
    set_reg_sz(
        r"Software\Classes\*\shell\QuickDrop\command",
        None,
        &cmd_val,
    );

    // For folders
    set_reg_sz(
        r"Software\Classes\Directory\shell\QuickDrop",
        None,
        "Отправить через QuickDrop",
    );
    set_reg_sz(
        r"Software\Classes\Directory\shell\QuickDrop",
        Some("Icon"),
        &icon_val,
    );
    set_reg_sz(
        r"Software\Classes\Directory\shell\QuickDrop\command",
        None,
        &cmd_val,
    );

    // Immediately notify Windows Explorer to refresh context menu icon cache
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null());
    }
}

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let subkey_w = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let mut hkey: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let val_w = to_wide("QuickDrop");
        let mut size: u32 = 0;
        let exists = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut size,
        ) == 0;
        RegCloseKey(hkey);
        exists
    }
}

pub fn set_autostart(enabled: bool) {
    if enabled {
        let exe = current_exe_str();
        set_reg_sz(
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            Some("QuickDrop"),
            &format!("\"{}\"", exe),
        );
    } else {
        unsafe {
            let subkey_w = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
            let mut hkey: HKEY = null_mut();
            if RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_WRITE, &mut hkey) == 0 {
                let val_w = to_wide("QuickDrop");
                RegDeleteValueW(hkey, val_w.as_ptr());
                RegCloseKey(hkey);
            }
        }
    }
}

pub fn open_folder_in_explorer(path: &PathBuf) {
    let op = to_wide("open");
    let target = to_wide(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(
            null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Shows a native Windows topmost dialog with the 6-digit pairing PIN.
pub fn show_pin_dialog(pin: &str, pc_name: &str) {
    let text = format!(
        "Код привязки QuickDrop для ПК «{}»:\n\n          {}\n\nОткройте QuickDrop на смартфоне Samsung и введите этот 6-значный PIN.\nУстройства свяжутся автоматически без ввода IP-адреса.",
        pc_name, pin
    );
    let title = "QuickDrop — Привязка устройства";
    std::thread::spawn(move || {
        let text_w = to_wide(&text);
        let title_w = to_wide(title);
        unsafe {
            MessageBoxW(
                null_mut(),
                text_w.as_ptr(),
                title_w.as_ptr(),
                MB_OK | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND,
            );
        }
    });
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Displays a native Windows 11 Toast notification using our registered AUMID (`QuickDrop.App`).
pub fn show_toast_notification(title: &str, message: &str) {
    let title_esc = xml_escape(title).replace('\'', "''");
    let message_esc = xml_escape(message).replace('\'', "''");
    std::thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        let ps_script = format!(
            "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
             [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; \
             $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
             $xml.LoadXml('<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>'); \
             $toast = New-Object Windows.UI.Notifications.ToastNotification $xml; \
             $notifier = [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{}'); \
             $notifier.Show($toast);",
            title_esc, message_esc, APP_AUMID
        );
        let _ = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps_script,
            ])
            .creation_flags(0x0800_0000)
            .output();
    });
}

/// Opens native Win32 multi-file picker dialog.
pub fn pick_files_dialog() -> Vec<PathBuf> {
    unsafe {
        let mut buf = vec![0u16; 32768];
        let filter = to_wide("Все файлы (*.*)\0*.*\0");
        let title = to_wide("QuickDrop — Выберите файлы для отправки");

        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = null_mut() as HWND;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_EXPLORER | OFN_ALLOWMULTISELECT | OFN_FILEMUSTEXIST;

        if GetOpenFileNameW(&mut ofn) == 0 {
            return Vec::new();
        }

        // Parse double-null terminated list
        let mut parts = Vec::new();
        let mut start = 0;
        while start < buf.len() {
            if buf[start] == 0 {
                break;
            }
            let mut end = start;
            while end < buf.len() && buf[end] != 0 {
                end += 1;
            }
            parts.push(String::from_utf16_lossy(&buf[start..end]));
            start = end + 1;
        }

        if parts.is_empty() {
            Vec::new()
        } else if parts.len() == 1 {
            vec![PathBuf::from(&parts[0])]
        } else {
            let dir = PathBuf::from(&parts[0]);
            parts[1..].iter().map(|name| dir.join(name)).collect()
        }
    }
}

#[allow(dead_code)]
pub fn _keep_shell_notify_import() {
    let _ = (
        Shell_NotifyIconW,
        NIF_INFO,
        NIIF_USER,
        NIM_MODIFY,
        std::mem::size_of::<NOTIFYICONDATAW>(),
        std::mem::size_of::<NOTIFYICONDATAW_0>(),
    );
}
