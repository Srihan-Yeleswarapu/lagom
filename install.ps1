# Copyright (c) 2026 Srihan Yeleswarapu.
# Licensed under the Apache License, Version 2.0 (LICENSE.md) — installing
# Lagom does not change its terms, and LICENSE.md travels inside the package.
#
# Lagom installer for Windows (macOS and Linux use install.sh).
#   irm https://github.com/Srihan-Yeleswarapu/lagom/releases/latest/download/install.ps1 | iex
# Flags: -Version vX.Y.Z, -Dir PATH, -Uninstall.

param(
    [string] $Version = '',
    [string] $Dir = '',
    [switch] $Uninstall
)

$ErrorActionPreference = 'Stop'

$Repo = 'Srihan-Yeleswarapu/lagom'

# GitHub refuses TLS 1.0; add TLS 1.2 on top of existing protocols for stock Windows 10.
try {
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch { }

function Write-Step([string] $Message) { Write-Host "==> $Message" }

# Read user PATH unexpanded and write it back as REG_EXPAND_SZ so %VAR% entries keep expanding.
# SetEnvironmentVariable writes REG_SZ and setx truncates, so neither is used.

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

function Get-PackageName {
    # Read PROCESSOR_ARCHITEW6432 first: a 32-bit host hides the real chip there.
    $arch = $env:PROCESSOR_ARCHITECTURE
    if ($env:PROCESSOR_ARCHITEW6432) { $arch = $env:PROCESSOR_ARCHITEW6432 }
    switch ($arch.ToUpperInvariant()) {
        'AMD64' { return 'lagom-Windows.zip' }
        'ARM64' {
            # No native ARM64 package yet (cranelift-object 0.122 can't emit it); x64 runs under emulation.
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
    # PowerShell 5.1 needs -UseBasicParsing; PowerShell 7 does not.
    $params = @{ Uri = $uri; OutFile = $OutFile }
    if ($PSVersionTable.PSVersion.Major -lt 6) { $params['UseBasicParsing'] = $true }
    Invoke-WebRequest @params
}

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
    # Compress-Archive pairs with Expand-Archive; Explorer reads the same layout.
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
