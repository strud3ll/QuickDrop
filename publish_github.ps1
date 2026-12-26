# QuickDrop GitHub Release Publisher
# Builds PC/QuickDrop.exe (cargo build --release) and signed Android/QuickDrop.apk (clean assembleRelease),
# copies both artifacts to repo root, and creates/updates the GitHub Release `v<VERSION>` with both assets.
param(
    [string]$Notes = "Обновление QuickDrop: встроенные автообновления через GitHub Releases, ускоренная передача файлов (1 МБ чанки + 4 МБ TCP буферы) и исправление EPERM под VPN."
)
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path

# 1. Read version from Android/version.properties (fallback PC/Cargo.toml)
$Version = "1.0.9"
$verProps = Join-Path $Root "Android\version.properties"
if (Test-Path $verProps) {
    foreach ($line in Get-Content $verProps) {
        if ($line -match '^VERSION_NAME=(.+)') { $Version = $Matches[1].Trim() }
    }
}
$Tag = "v$Version"
Write-Host "=== QuickDrop Release Pipeline: $Tag ==="

# 2. Build PC/QuickDrop.exe
Write-Host "=== Building PC/QuickDrop.exe ==="
Push-Location (Join-Path $Root "PC")
cargo build --release
if ($LASTEXITCODE -ne 0) { Pop-Location; throw "cargo build --release failed" }
Pop-Location

Stop-Process -Name QuickDrop -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 400
Copy-Item (Join-Path $Root "PC\target\release\QuickDrop.exe") (Join-Path $Root "PC\QuickDrop.exe") -Force
Copy-Item (Join-Path $Root "PC\target\release\QuickDrop.exe") (Join-Path $Root "QuickDrop.exe") -Force

# 3. Build signed Android/QuickDrop.apk
Write-Host "=== Building Android/QuickDrop.apk ==="
$gradle = "C:\Users\Admin\.gradle\wrapper\dists\gradle-9.1.0-bin\9agqghryom9wkf8r80qlhnts3\gradle-9.1.0\bin\gradle.bat"
Push-Location (Join-Path $Root "Android")
& $gradle clean assembleRelease --no-daemon
if ($LASTEXITCODE -ne 0) { Pop-Location; throw "Gradle assembleRelease failed" }
Pop-Location

Copy-Item (Join-Path $Root "Android\app\build\outputs\apk\release\app-release.apk") (Join-Path $Root "Android\QuickDrop.apk") -Force
Copy-Item (Join-Path $Root "Android\app\build\outputs\apk\release\app-release.apk") (Join-Path $Root "QuickDrop.apk") -Force

# Restart updated QuickDrop.exe in tray
Start-Process (Join-Path $Root "QuickDrop.exe")

# 4. Create or update GitHub Release with both assets
$exePath = Join-Path $Root "QuickDrop.exe"
$apkPath = Join-Path $Root "QuickDrop.apk"

Push-Location $Root
$prev = $ErrorActionPreference
$ErrorActionPreference = "Continue"
gh release view $Tag >$null 2>&1
$exists = ($LASTEXITCODE -eq 0)
$ErrorActionPreference = $prev

if ($exists) {
    Write-Host "=== Updating existing GitHub Release $Tag ==="
    gh release upload $Tag $exePath $apkPath --clobber
    gh release edit $Tag --notes $Notes
} else {
    Write-Host "=== Creating GitHub Release $Tag ==="
    gh release create $Tag $exePath $apkPath --title "QuickDrop $Tag" --notes $Notes
}
Pop-Location

Write-Host "=== Published QuickDrop $Tag to GitHub Releases! ==="
