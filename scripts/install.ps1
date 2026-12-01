<#
.SYNOPSIS
    CutLoop — One-Command Windows Installer & Launcher (Native Rust Binary)
.DESCRIPTION
    Builds or downloads the standalone native cutloop.exe binary, checks FFmpeg & GPU,
    bootstraps .env, and launches CutLoop Studio (zero Python required!).
.EXAMPLE
    .\scripts\install.ps1
    .\scripts\install.ps1 -NoLaunch
#>
param(
    [switch]$NoLaunch,
    [switch]$Desktop,
    [switch]$CreateShortcut,
    [int]$Port = 8420
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Set-Location $RepoRoot

Write-Host ""
Write-Host "======================================================" -ForegroundColor Cyan
Write-Host "   CutLoop v1.0 — Native Rust AI Video Studio Setup"   -ForegroundColor Cyan
Write-Host "======================================================" -ForegroundColor Cyan

# 1. Check FFmpeg
if (-not (Get-Command ffmpeg -ErrorAction SilentlyContinue)) {
    Write-Host "[*] FFmpeg not found — installing via winget..." -ForegroundColor Yellow
    if (Get-Command winget -ErrorAction SilentlyContinue) {
        winget install --id Gyan.FFmpeg -e --accept-source-agreements --accept-package-agreements
    } else {
        Write-Host "[!] Install FFmpeg (https://ffmpeg.org/download.html) and re-run." -ForegroundColor Red
        exit 1
    }
} else {
    Write-Host "[OK] FFmpeg detected" -ForegroundColor Green
}

# 2. Detect GPU (optional — CPU+RAM mode works too!)
if (Get-Command nvidia-smi -ErrorAction SilentlyContinue) {
    $gpu = & nvidia-smi --query-gpu=name,memory.total --format=csv,noheader 2>$null
    Write-Host "[OK] GPU: $gpu (NVENC hardware acceleration ready)" -ForegroundColor Green
} else {
    Write-Host "[i] No NVIDIA GPU detected — CPU+RAM mode (libx264 + Ollama/llama.cpp CPU) ready." -ForegroundColor Yellow
}

# 3. Locate or build native cutloop.exe
$binPath = Join-Path $RepoRoot "target\release\cutloop.exe"
if (-not (Test-Path $binPath)) {
    $env:Path = "$env:USERPROFILE\.cargo\bin;" + [System.Environment]::GetEnvironmentVariable("Path","Machine") + ";" + [System.Environment]::GetEnvironmentVariable("Path","User")
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Write-Host "[!] Rust cargo not found. Download prebuilt cutloop.exe from GitHub Releases or install Rust from https://rustup.rs" -ForegroundColor Red
        exit 1
    }
    Write-Host "[*] Compiling max-optimized native Rust binary (opt-level=3, fat LTO, mimalloc)..." -ForegroundColor Cyan
    & cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "Cargo release build failed" }
}
Write-Host "[OK] Native binary ready: $binPath" -ForegroundColor Green

# 4. Bootstrap .env
$envFile = Join-Path $RepoRoot ".env"
if (-not (Test-Path $envFile)) {
    Copy-Item (Join-Path $RepoRoot ".env.example") $envFile
    Write-Host "[OK] Created .env from .env.example" -ForegroundColor Green
}

if ($CreateShortcut) {
    $ws = New-Object -ComObject WScript.Shell
    $desk = [Environment]::GetFolderPath("Desktop")
    $lnk = $ws.CreateShortcut((Join-Path $desk "CutLoop Studio.lnk"))
    $lnk.TargetPath = $binPath
    $lnk.Arguments = "--desktop --port $Port"
    $lnk.WorkingDirectory = $RepoRoot.Path
    $lnk.Description = "CutLoop — Native Rust AI Video Studio"
    $lnk.Save()
    Write-Host "[OK] Created Desktop shortcut: CutLoop Studio.lnk" -ForegroundColor Green
}

Write-Host ""
Write-Host "[OK] CutLoop ready!" -ForegroundColor Green
Write-Host "     Studio URL : http://127.0.0.1:$Port" -ForegroundColor White
Write-Host "     Desktop App: .\target\release\cutloop.exe --desktop --port $Port" -ForegroundColor Gray
Write-Host ""

if (-not $NoLaunch) {
    if ($Desktop) {
        & $binPath --desktop --port $Port
    } else {
        & $binPath --port $Port
    }
}
