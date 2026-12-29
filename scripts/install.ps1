<#
.SYNOPSIS
    One-command Windows installer for Nova.
.DESCRIPTION
    Installs nova.exe from the latest GitHub Release (verifying SHA-256 when
    SHA256SUMS.txt is published), from a local binary (-LocalPath), or built
    from source (-FromSource), and optionally adds the install directory to the
    current user's PATH.
.EXAMPLE
    irm https://raw.githubusercontent.com/alizafarbati/nova-lang/main/scripts/install.ps1 | iex
.EXAMPLE
    .\scripts\install.ps1 -FromSource
.EXAMPLE
    .\scripts\install.ps1 -LocalPath .\target\release\nova.exe -InstallDir "$env:TEMP\nova_test" -NoPath
#>
param(
    [string]$InstallDir = $(if ($env:NOVA_INSTALL_DIR) { $env:NOVA_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Nova\bin' }),
    [string]$Version = 'latest',
    [string]$LocalPath = '',
    [switch]$FromSource,
    [switch]$NoPath,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$Repo = 'alizafarbati/nova-lang'
$Asset = 'nova-windows-x64.exe'
$Dest = Join-Path $InstallDir 'nova.exe'

if ($DryRun) {
    Write-Output "[dry-run] install dir: $InstallDir"
    Write-Output "[dry-run] destination: $Dest"
    if ($LocalPath) {
        Write-Output "[dry-run] source: local file '$LocalPath'"
    } elseif ($FromSource) {
        Write-Output "[dry-run] source: cargo build --release"
    } elseif ($Version -eq 'latest') {
        Write-Output "[dry-run] source: https://github.com/$Repo/releases/latest/download/$Asset"
    } else {
        Write-Output "[dry-run] source: https://github.com/$Repo/releases/download/$Version/$Asset"
    }
    Write-Output "[dry-run] update user PATH: $(-not $NoPath)"
    exit 0
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("nova_install_" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $Staged = Join-Path $TempDir 'nova.exe'

    if ($LocalPath) {
        if (-not (Test-Path -LiteralPath $LocalPath -PathType Leaf)) {
            throw "LocalPath not found: $LocalPath"
        }
        Copy-Item -LiteralPath $LocalPath -Destination $Staged -Force
    } elseif ($FromSource) {
        if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
            throw "cargo not found on PATH. Install Rust from https://rustup.rs first."
        }
        $RepoRoot = Split-Path -Parent $PSScriptRoot
        if (-not (Test-Path (Join-Path $RepoRoot 'Cargo.toml'))) {
            throw "Cannot find Cargo.toml relative to script ($RepoRoot)."
        }
        Push-Location $RepoRoot
        try {
            & cargo build --release
            if ($LASTEXITCODE -ne 0) {
                throw "cargo build --release failed (exit $LASTEXITCODE)"
            }
            Copy-Item -LiteralPath (Join-Path $RepoRoot 'target\release\nova.exe') -Destination $Staged -Force
        } finally {
            Pop-Location
        }
    } else {
        $BaseUrl = if ($Version -eq 'latest') {
            "https://github.com/$Repo/releases/latest/download"
        } else {
            "https://github.com/$Repo/releases/download/$Version"
        }
        $BinUrl = "$BaseUrl/$Asset"
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        Write-Output "Downloading $BinUrl ..."
        Invoke-WebRequest -Uri $BinUrl -OutFile $Staged -UseBasicParsing

        # Verify SHA-256 checksum if the release provides SHA256SUMS.txt.
        $SumsUrl = "$BaseUrl/SHA256SUMS.txt"
        $SumsPath = Join-Path $TempDir 'SHA256SUMS.txt'
        try {
            Invoke-WebRequest -Uri $SumsUrl -OutFile $SumsPath -UseBasicParsing
            $Line = Get-Content -LiteralPath $SumsPath | Where-Object { $_ -match "\s+\*?$([regex]::Escape($Asset))$" } | Select-Object -First 1
            if ($Line) {
                $Expected = ($Line -split '\s+')[0].ToLowerInvariant()
                $Actual = (Get-FileHash -LiteralPath $Staged -Algorithm SHA256).Hash.ToLowerInvariant()
                if ($Expected -ne $Actual) {
                    throw "SHA-256 mismatch for $Asset (expected $Expected, got $Actual)"
                }
                Write-Output "SHA-256 verified: $Actual"
            }
        } catch {
            if ($_.Exception.Message -like 'SHA-256 mismatch*') {
                throw
            }
            Write-Warning "SHA256SUMS.txt not available for this release; skipping checksum verification."
        }
    }

    # Basic PE sanity check ('MZ' magic) so HTML error pages are never installed.
    $Bytes = [System.IO.File]::ReadAllBytes($Staged)
    if ($Bytes.Length -lt 64 -or $Bytes[0] -ne 0x4D -or $Bytes[1] -ne 0x5A) {
        throw "Downloaded file is not a valid Windows executable."
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Copy-Item -LiteralPath $Staged -Destination $Dest -Force

    $VerOut = & $Dest --version
    if ($LASTEXITCODE -ne 0) {
        throw "Installed binary failed '--version' check."
    }
    Write-Output "Installed $VerOut -> $Dest"

    if (-not $NoPath) {
        $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $Entries = @()
        if ($UserPath) {
            $Entries = $UserPath -split ';' | Where-Object { $_ -ne '' }
        }
        $NormTarget = $InstallDir.TrimEnd('\').ToLowerInvariant()
        $Exists = $Entries | Where-Object { $_.TrimEnd('\').ToLowerInvariant() -eq $NormTarget }
        if (-not $Exists) {
            $NewPath = (($Entries + $InstallDir) -join ';')
            [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
            Write-Output "Added $InstallDir to your User PATH. Restart your terminal to use 'nova'."
        } else {
            Write-Output "$InstallDir is already on your User PATH."
        }
    }
    Write-Output "Run 'nova doctor' to verify your setup, or 'nova new hello' to start a project."
} finally {
    Remove-Item -LiteralPath $TempDir -Recurse -Force -ErrorAction SilentlyContinue
}
