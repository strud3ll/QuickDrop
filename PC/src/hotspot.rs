use crate::config::HTTP_PORT;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::os::windows::process::CommandExt;
use std::process::Command;

pub const TURBO_THRESHOLD_BYTES: u64 = 100 * 1024 * 1024; // 100 MB
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotspotInfo {
    pub ssid: String,
    pub password: String,
    pub host_ip: String,
    pub port: u16,
}

/// Detects the Windows Mobile Hotspot gateway IP (typically `192.168.137.1`).
fn detect_hotspot_ip() -> String {
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if let IpAddr::V4(v4) = iface.ip() {
                let o = v4.octets();
                if o[0] == 192 && o[1] == 168 && o[2] == 137 {
                    return v4.to_string();
                }
            }
        }
    }
    "192.168.137.1".to_string()
}

/// Enables Windows Mobile Hotspot (preferring 5 GHz band if supported) via WinRT
/// `NetworkOperatorTetheringManager`. Returns `None` silently if Wi-Fi/tethering is unavailable.
pub fn start_turbo_hotspot() -> Option<HotspotInfo> {
    let ps_script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
})[0]
function Await($WinRtTask, $ResultType) {
    $asTask = $asTaskGeneric.MakeGenericMethod($ResultType)
    $netTask = $asTask.Invoke($null, @($WinRtTask))
    $netTask.Wait(10000) | Out-Null
    return $netTask.Result
}
[Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType = WindowsRuntime] | Out-Null
[Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null
[Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null

$profile = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()
if (-not $profile) { exit 1 }
$mgr = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager]::CreateFromConnectionProfile($profile)
if (-not $mgr) { exit 1 }

$cfg = $mgr.GetCurrentAccessPointConfiguration()
try {
    # Prefer 5 GHz band when supported by the Wi-Fi adapter
    $bandEnum = [Windows.Networking.NetworkOperators.TetheringWiFiBand]::FiveGigahertz
    if ($cfg.IsBandSupported($bandEnum)) {
        $cfg.Band = $bandEnum
        $cfgTask = $mgr.ConfigureAccessPointAsync($cfg)
        $cfgTask.AsTask().Wait(5000) | Out-Null
    }
} catch {}

if ($mgr.TetheringOperationalState -ne 'On') {
    $res = Await ($mgr.StartTetheringAsync()) ([Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult])
    if ($res.Status -ne 'Success') { exit 1 }
}
$finalCfg = $mgr.GetCurrentAccessPointConfiguration()
@{ ssid = $finalCfg.Ssid; password = $finalCfg.Passphrase } | ConvertTo-Json -Compress
"#;

    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            ps_script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    if !out.status.success() {
        return None;
    }

    let raw = String::from_utf8_lossy(&out.stdout);
    let json: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let ssid = json.get("ssid")?.as_str()?.to_string();
    let password = json.get("password")?.as_str()?.to_string();
    if ssid.is_empty() || password.is_empty() {
        return None;
    }

    // Brief pause for the virtual AP interface (`192.168.137.1`) to come up
    std::thread::sleep(std::time::Duration::from_millis(600));
    let host_ip = detect_hotspot_ip();

    Some(HotspotInfo {
        ssid,
        password,
        host_ip,
        port: HTTP_PORT,
    })
}

/// Automatically turns off Windows Mobile Hotspot via `StopTetheringAsync()`.
pub fn stop_turbo_hotspot() {
    let ps_script = r#"
$ErrorActionPreference = 'SilentlyContinue'
[Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType = WindowsRuntime] | Out-Null
[Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null
$profile = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()
if ($profile) {
    $mgr = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager]::CreateFromConnectionProfile($profile)
    if ($mgr -and $mgr.TetheringOperationalState -eq 'On') {
        $mgr.StopTetheringAsync() | Out-Null
    }
}
"#;

    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            ps_script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Reads the currently selected file/folder paths from the active Windows Explorer window
/// (or Desktop) via COM `Shell.Application`.
pub fn get_selected_explorer_paths() -> Vec<std::path::PathBuf> {
    let ps_script = r#"
$ErrorActionPreference = 'SilentlyContinue'
Add-Type -TypeDefinition '
using System;
using System.Runtime.InteropServices;
public class WinFg {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
'
$fg = [WinFg]::GetForegroundWindow().ToInt64()
$shell = New-Object -ComObject Shell.Application
$paths = @()
foreach ($w in $shell.Windows()) {
    try {
        if ($w.HWND -eq $fg) {
            foreach ($item in $w.Document.SelectedItems()) {
                if ($item.Path) { $paths += $item.Path }
            }
            break
        }
    } catch {}
}
if ($paths.Count -eq 0) {
    # Fallback: take first Explorer window with a selection
    foreach ($w in $shell.Windows()) {
        try {
            $sel = $w.Document.SelectedItems()
            if ($sel.Count -gt 0) {
                foreach ($item in $sel) {
                    if ($item.Path) { $paths += $item.Path }
                }
                break
            }
        } catch {}
    }
}
$paths -join "`n"
"#;

    let Ok(out) = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            ps_script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };

    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|p| p.exists())
        .collect()
}
