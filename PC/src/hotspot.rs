use crate::config::{AppConfig, HTTP_PORT};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::net::IpAddr;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

pub const TURBO_THRESHOLD_BYTES: u64 = 100 * 1024 * 1024; // 100 MB
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Tracks whether QuickDrop itself turned on Windows Mobile Hotspot (so we never turn off
/// a hotspot that the user had already enabled manually prior to the transfer).
static STARTED_BY_QUICKDROP: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotspotInfo {
    pub ssid: String,
    pub password: String,
    pub host_ip: String,
    pub port: u16,
    pub band: String, // "5GHz" or "2.4GHz"
    pub started_by_us: bool,
}

/// Appends a timestamped diagnostic entry to `%LocalAppData%\QuickDrop\turbo_hotspot.log`.
pub fn log_hotspot(msg: &str) {
    let dir = AppConfig::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("turbo_hotspot.log");
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{}] {}\n", now_secs, msg);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Detects the exact IPv4 address of the Windows Mobile Hotspot virtual interface
/// (`Microsoft Wi-Fi Direct Virtual Adapter` / `Local Area Connection*` / `192.168.137.x`),
/// polling up to 3 seconds after `TetheringOperationalState == On`.
fn detect_hotspot_virtual_ip(ps_hint_ip: Option<&str>) -> String {
    if let Some(ip) = ps_hint_ip {
        let trimmed = ip.trim();
        if !trimmed.is_empty() && trimmed != "0.0.0.0" && !trimmed.starts_with("169.254.") {
            return trimmed.to_string();
        }
    }

    for _ in 0..10 {
        if let Ok(ifaces) = if_addrs::get_if_addrs() {
            // 1. Prefer classic ICS / Wi-Fi Direct subnet 192.168.137.x
            for iface in &ifaces {
                if let IpAddr::V4(v4) = iface.ip() {
                    let o = v4.octets();
                    if o[0] == 192 && o[1] == 168 && o[2] == 137 {
                        return v4.to_string();
                    }
                }
            }
            // 2. Check adapter name matching Wi-Fi Direct / Local Area Connection*
            for iface in &ifaces {
                if iface.is_loopback() {
                    continue;
                }
                let lower = iface.name.to_ascii_lowercase();
                if (lower.contains("wi-fi direct")
                    || lower.contains("local area connection*")
                    || lower.contains("*"))
                    && !lower.contains("bluetooth")
                {
                    if let IpAddr::V4(v4) = iface.ip() {
                        if !v4.is_link_local() && !v4.is_unspecified() {
                            return v4.to_string();
                        }
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    "192.168.137.1".to_string()
}

/// Checks tethering capability, configures 5 GHz band when supported (with automatic fallback
/// to Auto/2.4 GHz on Windows 11 single-radio channel conflicts), waits up to 12 seconds for
/// `TetheringOperationalState == On`, and reads the real virtual adapter IPv4.
pub fn start_turbo_hotspot() -> Option<HotspotInfo> {
    log_hotspot("=== Turbo-Hotspot start requested (file queue > 100 MB) ===");

    let ps_script = r#"
$ErrorActionPreference = 'Stop'
try {
    Add-Type -AssemblyName System.Runtime.WindowsRuntime
    $methods = [System.WindowsRuntimeSystemExtensions].GetMethods()
    $asTaskOp = ($methods | Where-Object {
        $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
        $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
    })[0]
    $asTaskAct = ($methods | Where-Object {
        $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
        $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction'
    })[0]

    function AwaitOp($WinRtTask, $ResultType, $TimeoutMs) {
        $generic = $asTaskOp.MakeGenericMethod($ResultType)
        $netTask = $generic.Invoke($null, @($WinRtTask))
        if (-not $netTask.Wait($TimeoutMs)) { throw "Timeout awaiting WinRT operation" }
        return $netTask.Result
    }
    function AwaitAct($WinRtAction, $TimeoutMs) {
        $netTask = $asTaskAct.Invoke($null, @($WinRtAction))
        if (-not $netTask.Wait($TimeoutMs)) { throw "Timeout awaiting WinRT action" }
    }

    [Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType = WindowsRuntime] | Out-Null
    [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null
    [Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null
    [Windows.Networking.NetworkOperators.TetheringWiFiBand, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null
    [Windows.Networking.NetworkOperators.TetheringOperationalState, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null

    $profile = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()
    if (-not $profile) {
        $all = [Windows.Networking.Connectivity.NetworkInformation]::GetConnectionProfiles()
        if ($all -and $all.Count -gt 0) { $profile = $all[0] }
    }
    if (-not $profile) {
        @{ ok = $false; error = "No active Windows ConnectionProfile found" } | ConvertTo-Json -Compress
        exit 0
    }

    $cap = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager]::GetTetheringCapabilityFromConnectionProfile($profile)
    if ("$cap" -ne "Enabled") {
        @{ ok = $false; error = "GetTetheringCapability returned $cap (profile=$($profile.ProfileName))" } | ConvertTo-Json -Compress
        exit 0
    }

    $mgr = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager]::CreateFromConnectionProfile($profile)
    if (-not $mgr) {
        @{ ok = $false; error = "CreateFromConnectionProfile returned null" } | ConvertTo-Json -Compress
        exit 0
    }

    $wasAlreadyOn = ("$($mgr.TetheringOperationalState)" -eq "On")
    $cfg = $mgr.GetCurrentAccessPointConfiguration()
    $band5 = [Windows.Networking.NetworkOperators.TetheringWiFiBand]::FiveGigahertz
    $bandAuto = [Windows.Networking.NetworkOperators.TetheringWiFiBand]::Auto

    $supports5 = $false
    try { $supports5 = $cfg.IsBandSupported($band5) } catch { $supports5 = $false }

    $selectedBandLabel = if ($supports5) { "5GHz" } else { "2.4GHz" }

    if (-not $wasAlreadyOn) {
        if ($supports5 -and "$($cfg.Band)" -ne "FiveGigahertz") {
            try {
                $cfg.Band = $band5
                AwaitAct ($mgr.ConfigureAccessPointAsync($cfg)) 6000
            } catch {
                $selectedBandLabel = "2.4GHz"
            }
        }

        $res = AwaitOp ($mgr.StartTetheringAsync()) ([Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult]) 12000
        if ("$($res.Status)" -ne "Success") {
            # Windows 11 single-radio Wi-Fi channel conflict fallback: retry with Auto band
            try {
                $cfg = $mgr.GetCurrentAccessPointConfiguration()
                $cfg.Band = $bandAuto
                AwaitAct ($mgr.ConfigureAccessPointAsync($cfg)) 6000
                $selectedBandLabel = "2.4GHz"
                $res = AwaitOp ($mgr.StartTetheringAsync()) ([Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult]) 12000
            } catch {}
        }

        if ("$($res.Status)" -ne "Success") {
            @{ ok = $false; error = "StartTetheringAsync failed: status=$($res.Status) msg=$($res.AdditionalErrorMessage)" } | ConvertTo-Json -Compress
            exit 0
        }
    }

    # Wait up to 12 seconds for TetheringOperationalState == On
    $deadline = (Get-Date).AddSeconds(12)
    while ("$($mgr.TetheringOperationalState)" -ne "On" -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
    }
    if ("$($mgr.TetheringOperationalState)" -ne "On") {
        @{ ok = $false; error = "Timed out (12s) waiting for TetheringOperationalState.On (state=$($mgr.TetheringOperationalState))" } | ConvertTo-Json -Compress
        exit 0
    }

    $finalCfg = $mgr.GetCurrentAccessPointConfiguration()
    $actualBand = "$($finalCfg.Band)"
    if ($actualBand -eq "FiveGigahertz") {
        $selectedBandLabel = "5GHz"
    } elseif ($actualBand -eq "TwoPointFourGigahertz") {
        $selectedBandLabel = "2.4GHz"
    }

    # Detect IPv4 of Microsoft Wi-Fi Direct Virtual Adapter
    $apIp = ""
    for ($i = 0; $i -lt 12; $i++) {
        $cand = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object {
            $_.IPAddress -like "192.168.137.*" -or
            $_.InterfaceAlias -like "*Wi-Fi Direct*" -or
            $_.InterfaceAlias -like "*Local Area Connection`**" -or
            $_.InterfaceAlias -like "*Подключение по локальной сети`**"
        } | Select-Object -First 1
        if ($cand -and $cand.IPAddress) {
            $apIp = $cand.IPAddress
            break
        }
        Start-Sleep -Milliseconds 250
    }

    @{
        ok = $true
        ssid = $finalCfg.Ssid
        password = $finalCfg.Passphrase
        band = $selectedBandLabel
        host_ip = $apIp
        started_by_us = (-not $wasAlreadyOn)
    } | ConvertTo-Json -Compress
} catch {
    @{ ok = $false; error = "$($_.Exception.Message)" } | ConvertTo-Json -Compress
}
"#;

    let out = match Command::new("powershell.exe")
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
    {
        Ok(o) => o,
        Err(e) => {
            log_hotspot(&format!("ERROR spawning powershell for hotspot: {}", e));
            return None;
        }
    };

    let raw = String::from_utf8_lossy(&out.stdout);
    let trimmed = raw.trim();
    let json: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            log_hotspot(&format!(
                "ERROR parsing hotspot JSON ({}): stdout='{}' stderr='{}'",
                e,
                trimmed,
                stderr.trim()
            ));
            return None;
        }
    };

    if json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let err_msg = json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown tethering error");
        log_hotspot(&format!(
            "Hotspot unavailable -> falling back to home Wi-Fi. Reason: {}",
            err_msg
        ));
        return None;
    }

    let ssid = json
        .get("ssid")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let password = json
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if ssid.is_empty() || password.is_empty() {
        log_hotspot("Hotspot returned empty SSID or Passphrase -> falling back to home Wi-Fi.");
        return None;
    }

    let band = json
        .get("band")
        .and_then(|v| v.as_str())
        .unwrap_or("5GHz")
        .to_string();
    let started_by_us = json
        .get("started_by_us")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let ps_ip = json.get("host_ip").and_then(|v| v.as_str());
    let host_ip = detect_hotspot_virtual_ip(ps_ip);

    if started_by_us {
        STARTED_BY_QUICKDROP.store(true, Ordering::SeqCst);
    }

    log_hotspot(&format!(
        "Hotspot READY: SSID='{}', Band={}, GatewayIP={}:{}, StartedByQuickDrop={}",
        ssid, band, host_ip, HTTP_PORT, started_by_us
    ));

    Some(HotspotInfo {
        ssid,
        password,
        host_ip,
        port: HTTP_PORT,
        band,
        started_by_us,
    })
}

/// Turns off Windows Mobile Hotspot via `StopTetheringAsync()` ONLY if QuickDrop itself turned it on.
pub fn stop_turbo_hotspot(reason: &str) {
    let was_ours = STARTED_BY_QUICKDROP.swap(false, Ordering::SeqCst);
    if !was_ours {
        log_hotspot(&format!(
            "stop_turbo_hotspot({}) skipped: hotspot was not started by QuickDrop.",
            reason
        ));
        return;
    }

    log_hotspot(&format!("Stopping Turbo-Hotspot (reason: {})...", reason));

    let ps_script = r#"
$ErrorActionPreference = 'SilentlyContinue'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskOp = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
})[0]
[Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType = WindowsRuntime] | Out-Null
[Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null
[Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult, Windows.Networking.NetworkOperators, ContentType = WindowsRuntime] | Out-Null
$profile = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()
if (-not $profile) {
    $all = [Windows.Networking.Connectivity.NetworkInformation]::GetConnectionProfiles()
    if ($all -and $all.Count -gt 0) { $profile = $all[0] }
}
if ($profile) {
    $mgr = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager]::CreateFromConnectionProfile($profile)
    if ($mgr -and "$($mgr.TetheringOperationalState)" -eq "On") {
        $generic = $asTaskOp.MakeGenericMethod([Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult])
        $netTask = $generic.Invoke($null, @($mgr.StopTetheringAsync()))
        $netTask.Wait(8000) | Out-Null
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
