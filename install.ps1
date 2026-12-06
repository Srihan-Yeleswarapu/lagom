# Copyright (c) 2026 Srihan Yeleswarapu.
# Source available under the Lagom License (LICENSE.md) — installing Lagom
# does not change its terms, and LICENSE.md travels inside the package.
#
# Lagom installer & uninstaller for Windows (10/11; macOS and Linux use install.sh).
#
# One line, from any PowerShell window:
#
#   irm https://github.com/Srihan-Yeleswarapu/lagom/releases/latest/download/install.ps1 | iex
#
# Or, with a downloaded copy:
#
#   .\install.ps1                          install the latest release
#   .\install.ps1 -Version v0.3.0          install a pinned release
#   .\install.ps1 -Dir C:\tools\lagom      install somewhere specific
#   .\install.ps1 -Uninstall               remove it again (folder + PATH entry)
#
# This script ships as a release asset: `irm` it from a release page, or
# download install.ps1 from the Assets list — no clone either way.
#
# What it does: pick the package for this PC's chip, verify its sha256, unpack
# to $HOME\.lagom, unblock it (an unsigned download carries the mark
# SmartScreen argues about), sanity-check the binary, and add that one folder
# to your *user* PATH — idempotently, never twice, no admin required.
# What it never does: touch a cargo install (remove that with
# `cargo uninstall lagom`), edit the machine-wide PATH, or write anywhere
# outside the install folder, your user PATH value, and the temp folder.
#
# The install is exactly two things: a folder (lagom.exe + its bundled
# lib\lagom runtime) and one PATH entry. -Uninstall removes both.

param(
    [string] $Version = '',
    [string] $Dir = '',
    [switch] $Uninstall
)

$ErrorActionPreference = 'Stop'

$Repo = 'Srihan-Yeleswarapu/lagom'

# Windows PowerShell 5.1 can still offer TLS 1.0 to GitHub, which refuses it;
# asking for 1.2 in addition to whatever is already enabled is what makes the
# one-liner work on a stock Windows 10 machine.
try {
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch { }

function Write-Step([string] $Message) { Write-Host "==> $Message" }

# ---------------------------------------------------------------- user PATH
# The user PATH lives in HKCU\Environment. It is read *unexpanded* and written
# back as REG_EXPAND_SZ so an existing entry like %USERPROFILE%\bin keeps
# expanding: [Environment]::SetEnvironmentVariable rewrites the value as
# REG_SZ (which stops expansion) and `setx` truncates long values. Neither is
# used — this is the same edit the "Edit environment variables for your
# account" dialog makes.

function Get-UserPathValue {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
    if (-not $key) { return '' }
    try {
        $raw = $key.GetValue('Path', $null,
            [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $raw) { return '' }
        return [string]$raw
    } finally { $key.Close() }
}

function Set-UserPathValue([string] $Value) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        if ($Value -eq '') {
            # Back to the state before any install: no user Path value at all.
            $key.DeleteValue('Path', $false)
        } else {
            $key.SetValue('Path', $Value, [Microsoft.Win32.RegistryValueKind]::ExpandString)
        }
    } finally { $key.Close() }
}

function Split-PathEntries([string] $Value) {
    return @($Value -split ';' | Where-Object { $_.Trim() -ne '' } | ForEach-Object { $_.Trim() })
}

function Test-SameFolder([string] $Entry, [string] $Folder) {
    return ($Entry.TrimEnd('\') -ieq $Folder.TrimEnd('\'))
}

function Add-UserPath([string] $Folder) {
    $entries = @(Split-PathEntries (Get-UserPathValue))
    foreach ($entry in $entries) {
        if (Test-SameFolder $entry $Folder) { return 'already' }
    }
    $entries += $Folder
    Set-UserPathValue ($entries -join ';')
    return 'added'
}

function Remove-UserPath([string] $Folder) {
    $entries = @(Split-PathEntries (Get-UserPathValue))
    $kept = @($entries | Where-Object { -not (Test-SameFolder $_ $Folder) })
    if ($kept.Count -eq $entries.Count) { return 'absent' }
    Set-UserPathValue ($kept -join ';')
    return 'removed'
}

# ------------------------------------------------------------------ package
function Get-PackageName {
    # A 32-bit host hides the real chip in PROCESSOR_ARCHITEW6432, so it is
    # read first: an ARM64 PC must never be handed a 32-bit guess.
    $arch = $env:PROCESSOR_ARCHITECTURE
    if ($env:PROCESSOR_ARCHITEW6432) { $arch = $env:PROCESSOR_ARCHITEW6432 }
    switch ($arch.ToUpperInvariant()) {
        'AMD64' { return 'lagom-Windows.zip' }
        'ARM64' {
            # Windows on ARM runs x64 binaries under its own emulation; there
            # is no native ARM64 Windows package yet (cranelift-object 0.122
            # cannot emit its relocations), so the x64 build is the right one.
            Write-Host "note: this is an ARM64 PC - installing the x64 package, which runs under Windows' x64 emulation."
            return 'lagom-Windows.zip'
        }
        default {
            throw "unsupported Windows architecture: $arch (this installer covers x64 and ARM64 Windows)"
        }
    }
}

function Resolve-LatestVersion {
    $uri = "https://api.github.com/repos/$Repo/releases/latest"
    $response = Invoke-RestMethod -Uri $uri -Headers @{
        'User-Agent' = 'lagom-installer'
        'Accept'     = 'application/vnd.github+json'
    }
    if (-not $response.tag_name) { throw "could not read the latest release tag from $uri" }
    return [string]$response.tag_name
}

function Get-ReleaseAsset([string] $Name, [string] $OutFile) {
    $uri = "https://github.com/$Repo/releases/download/$Version/$Name"
    Write-Step "downloading $Version $Name"
    # Windows PowerShell 5.1 needs -UseBasicParsing on hosts without the
    # legacy IE engine; PowerShell 7 removed the need for it. Passing it only
    # where it is required keeps one call correct on both.
    $params = @{ Uri = $uri; OutFile = $OutFile }
    if ($PSVersionTable.PSVersion.Major -lt 6) { $params['UseBasicParsing'] = $true }
    Invoke-WebRequest @params
}

# ----------------------------------------------------------------- uninstall
if (-not $Dir) { $Dir = Join-Path $HOME '.lagom' }
$Dir = [IO.Path]::GetFullPath($Dir)

if ($Uninstall) {
    if (-not (Test-Path -LiteralPath $Dir)) {
        Write-Host "nothing to uninstall - $Dir does not exist."
        return
    }
    if (Test-Path -LiteralPath (Join-Path $Dir 'Cargo.toml')) {
        throw "refusing: $Dir holds Cargo.toml - a source checkout, not an install."
    }
    Remove-Item -LiteralPath $Dir -Recurse -Force
    Write-Step "removed $Dir"
    switch (Remove-UserPath $Dir) {
        'removed' { Write-Step "removed $Dir from your user PATH (open a new terminal)" }
        default { Write-Step "$Dir was not on your user PATH (nothing to clean)" }
    }
    Write-Host "`nlagom is uninstalled. Open a new terminal; 'lagom' is gone."
    return
}

# ------------------------------------------------------------------- install
if (-not $Version) { $Version = Resolve-LatestVersion }
$package = Get-PackageName
$temp = Join-Path ([IO.Path]::GetTempPath()) ('lagom-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp -Force | Out-Null

try {
    $archive = Join-Path $temp $package
    $sums = Join-Path $temp 'sha256sums.txt'
    Get-ReleaseAsset $package $archive
    Get-ReleaseAsset 'sha256sums.txt' $sums

    $expected = $null
    foreach ($line in Get-Content -LiteralPath $sums) {
        $parts = @($line -split '\s+' | Where-Object { $_ -ne '' })
        if ($parts.Count -ge 2 -and $parts[1].TrimStart('*') -eq $package) {
            $expected = $parts[0].ToLowerInvariant()
            break
        }
    }
    if (-not $expected) {
        throw "sha256sums.txt has no line for $package - refusing a download it cannot verify."
    }
    $actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "sha256 verification failed for $package (expected $expected, got $actual) - do not install a corrupted download."
    }
    Write-Step 'sha256 OK'

    New-Item -ItemType Directory -Path $Dir -Force | Out-Null
    # Compress-Archive on the publishing side and Expand-Archive here are the
    # pair Windows itself uses, so Explorer and this script read one layout.
    Expand-Archive -LiteralPath $archive -DestinationPath $Dir -Force
    Get-ChildItem -LiteralPath $Dir -Recurse -File | ForEach-Object {
        try { Unblock-File -LiteralPath $_.FullName } catch { }
    }

    $exe = Join-Path $Dir 'lagom.exe'
    if (-not (Test-Path -LiteralPath $exe)) {
        throw "the package did not contain lagom.exe - keep lagom.exe and its lib folder together and report this."
    }
    $identity = @(& $exe version 2>&1)
    if ($LASTEXITCODE -ne 0) {
        throw "installed, but '$exe version' would not run - see the release page's Troubleshooting."
    }
    Write-Step "installed to $Dir ($($identity[0]))"

    switch (Add-UserPath $Dir) {
        'already' { Write-Step "PATH already contains $Dir (no change)" }
        default   { Write-Step "added $Dir to your user PATH (open a new terminal to use plain 'lagom')" }
    }

    Write-Host @"

Done. Try it now, before PATH catches up:

  & "$exe" new hello
  cd hello
  & "$exe" run

(after opening a new terminal, plain 'lagom run' works from anywhere)
To uninstall: .\install.ps1 -Uninstall
"@
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
