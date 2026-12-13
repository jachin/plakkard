# Builds Plakkard for Windows, a zip and an installer to hand out, in
# target\bundle\:
#
#   .\scripts\dev.ps1 bundle            (or run this script directly)
#
# - Plakkard-<version>-windows-<arch>.zip: unzip and run, anywhere.
# - Plakkard-<version>-windows-<arch>-setup.exe: installs per user (no admin
#   rights), with a Start menu entry and an uninstaller; see
#   scripts\plakkard.iss. Needs Inno Setup 6 (winget install
#   JRSoftware.InnoSetup); skipped with a warning without it.
# - Release build for x64 (and ARM64 too when that Rust target is installed:
#   rustup target add aarch64-pc-windows-msvc). Windows 10 and 11.
# - plakkard.exe carries its icon and version (build.rs). The MSVC runtime is
#   linked statically, so the .exe needs nothing installed beside it.
# - Videos need ffmpeg.exe and ffprobe.exe; the app looks next to plakkard.exe
#   and on PATH. -Ffmpeg <folder> puts them in the zip, with ffmpeg's license
#   (a GPL build with libx264, such as winget's Gyan.FFmpeg, makes the zip
#   GPL-bound to hand out). Without it, people install ffmpeg themselves.
# - Signing: set PLAKKARD_SIGN_CERT to a code-signing certificate's
#   thumbprint (in the CurrentUser\My store) to sign with signtool (the
#   app, the installer and its uninstaller). Unsigned
#   builds run, but SmartScreen warns on other PCs ("More info" -> "Run
#   anyway").

param(
    # Folder with ffmpeg.exe and ffprobe.exe to include ("path" = found on PATH).
    [string]$Ffmpeg
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

# Runs a program and fails on its exit code. Its stderr (cargo's progress)
# mustn't count as an error: Windows PowerShell makes it one when output is
# redirected, which 'Stop' would end the script on.
function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments)
    $ErrorActionPreference = 'Continue'
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe $($Arguments -join ' ') failed" }
}

$name = 'Plakkard'
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$out = 'target\bundle'
New-Item -ItemType Directory -Force $out | Out-Null

# Static CRT: no "VCRUNTIME140.dll was not found" on PCs without the
# Visual C++ redistributable. (With --target, RUSTFLAGS reaches only the
# app, not build scripts.)
$env:RUSTFLAGS = (@($env:RUSTFLAGS, '-C target-feature=+crt-static') | Where-Object { $_ }) -join ' '

$installed = rustup target list --installed
$targets = @('x86_64-pc-windows-msvc')
if ($installed -contains 'aarch64-pc-windows-msvc') { $targets += 'aarch64-pc-windows-msvc' }

if ($Ffmpeg -eq 'path') {
    $found = Get-Command ffmpeg.exe -ErrorAction SilentlyContinue
    if (-not $found) { throw 'ffmpeg.exe is not on PATH' }
    $Ffmpeg = Split-Path $found.Source -Parent
}
if ($Ffmpeg) {
    foreach ($tool in 'ffmpeg.exe', 'ffprobe.exe') {
        if (-not (Test-Path (Join-Path $Ffmpeg $tool))) { throw "$tool is not in $Ffmpeg" }
    }
}

# Inno Setup's compiler: on PATH, or where its installer puts it (per user
# or for everyone).
$iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
if (-not $iscc) {
    $iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
}

$made = @()
foreach ($t in $targets) {
    Write-Host "Building for $t..."
    Invoke-Native cargo @('build', '--release', '--locked', '--target', $t)

    $arch = if ($t -like 'aarch64*') { 'arm64' } else { 'x64' }
    $stage = Join-Path $out "$name-$version-windows-$arch"
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    New-Item -ItemType Directory $stage | Out-Null
    $exe = Join-Path $stage 'plakkard.exe'
    Copy-Item "target\$t\release\plakkard.exe" $exe

    if ($env:PLAKKARD_SIGN_CERT) {
        Invoke-Native signtool @('sign', '/sha1', $env:PLAKKARD_SIGN_CERT, '/fd', 'SHA256',
            '/tr', 'http://timestamp.digicert.com', '/td', 'SHA256', $exe)
    }

    # ffmpeg is built for x64; Windows on ARM runs it emulated.
    if ($Ffmpeg) {
        Copy-Item (Join-Path $Ffmpeg 'ffmpeg.exe'), (Join-Path $Ffmpeg 'ffprobe.exe') $stage
        $license = Get-ChildItem (Split-Path $Ffmpeg -Parent), $Ffmpeg -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^(LICENSE|COPYING)' } | Select-Object -First 1
        if ($license) { Copy-Item $license.FullName (Join-Path $stage 'ffmpeg-LICENSE.txt') }
        else { Write-Warning "no ffmpeg license file found near $Ffmpeg; add it to the zip by hand" }
    }

    $zip = "$stage.zip"
    if (Test-Path $zip) { Remove-Item -Force $zip }
    Compress-Archive -Path $stage -DestinationPath $zip
    $made += $zip

    if ($iscc) {
        $iss = @("/DAppVersion=$version", "/DArch=$arch", "/DSourceDir=$((Resolve-Path $stage).Path)",
            "/DOutputDir=$((Resolve-Path $out).Path)", '/Q')
        if ($env:PLAKKARD_SIGN_CERT) {
            $iss += '/DSign', ("/Ssign=signtool sign /sha1 $env:PLAKKARD_SIGN_CERT /fd SHA256 " +
                '/tr http://timestamp.digicert.com /td SHA256 $f')
        }
        Invoke-Native $iscc ($iss + 'scripts\plakkard.iss')
        $made += Join-Path $out "$name-$version-windows-$arch-setup.exe"
    }
}

Write-Host ''
foreach ($file in $made) {
    $size = '{0:N1} MB' -f ((Get-Item $file).Length / 1MB)
    Write-Host "$file  ($size, version $version)"
}
if (-not $iscc) { Write-Warning 'Inno Setup not found: no installer (winget install JRSoftware.InnoSetup)' }
if ($env:PLAKKARD_SIGN_CERT) { Write-Host "Signed with $env:PLAKKARD_SIGN_CERT" } else { Write-Host 'Not signed' }
if (-not $Ffmpeg) { Write-Host 'Without ffmpeg: video import needs ffmpeg installed (-Ffmpeg path to include it)' }
