<#
.SYNOPSIS
    Cross-checks the builtin-call alternation in the Nova TextMate grammar
    against the live builtin catalog (`nova doc --json`).

.DESCRIPTION
    Extracts the `(?:name|name|...)` alternation from
    syntaxes/nova.tmLanguage.json -> repository["builtin-call"].match and
    compares it, as a set, with the `name` fields of `nova doc --json`.
    Exits 0 when the sets match exactly, 1 otherwise.

.PARAMETER NovaExe
    Path to nova.exe. Defaults to $env:NOVA_EXE, then `nova` on PATH.

.PARAMETER Grammar
    Path to the tmLanguage file. Defaults to ../syntaxes/nova.tmLanguage.json.

.PARAMETER Update
    Rewrite the alternation in the grammar from the catalog instead of only
    reporting the mismatch.

.EXAMPLE
    powershell -File scripts/check-builtins.ps1 -NovaExe ..\..\..\target\release\nova.exe

.EXAMPLE
    powershell -File scripts/check-builtins.ps1 -Update
#>
[CmdletBinding()]
param(
    [string]$NovaExe,
    [string]$Grammar,
    [switch]$Update
)

$ErrorActionPreference = 'Stop'

# $PSScriptRoot is not yet populated while param defaults are evaluated (PS 5.1).
if (-not $Grammar) {
    $Grammar = Join-Path $PSScriptRoot '..\syntaxes\nova.tmLanguage.json'
}

if (-not $NovaExe) { $NovaExe = $env:NOVA_EXE }
if (-not $NovaExe) {
    $cmd = Get-Command nova -ErrorAction SilentlyContinue
    if ($cmd) { $NovaExe = $cmd.Source }
}
if (-not $NovaExe -or -not (Test-Path -LiteralPath $NovaExe)) {
    throw "nova executable not found: pass -NovaExe <path> or set NOVA_EXE"
}

# PS 5.1 decodes native stdout with the console codepage; nova emits UTF-8.
$prevEncoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
    $catalog = & $NovaExe doc --json | ConvertFrom-Json
} finally {
    [Console]::OutputEncoding = $prevEncoding
}
$catalogNames = @($catalog | ForEach-Object { $_.name } | Sort-Object -Unique)

$raw = Get-Content -LiteralPath $Grammar -Raw
$grammarJson = $raw | ConvertFrom-Json
$regex = $grammarJson.repository.'builtin-call'.match

$m = [regex]::Match($regex, '^\\b\(\?:([^()]*)\)\(\?=\\s\*\\\(\)$')
if (-not $m.Success) {
    throw "could not parse the builtin-call regex in $Grammar"
}
$grammarNames = @($m.Groups[1].Value -split '\|' | Sort-Object -Unique)

$missing = @($catalogNames | Where-Object { $grammarNames -notcontains $_ })
$extra   = @($grammarNames | Where-Object { $catalogNames -notcontains $_ })

if ($missing.Count -eq 0 -and $extra.Count -eq 0) {
    Write-Host "OK: $($catalogNames.Count) builtin names match nova doc --json"
    exit 0
}

Write-Host "MISMATCH: catalog=$($catalogNames.Count) grammar=$($grammarNames.Count)"
if ($missing.Count) { Write-Host "  missing from grammar: $($missing -join ', ')" }
if ($extra.Count)   { Write-Host "  stale in grammar:     $($extra -join ', ')" }

if ($Update) {
    $sorted = $catalogNames | Sort-Object @{ Expression = { $_.Length }; Descending = $true }, @{ Expression = { $_ }; Ascending = $true }
    $newRegex = '\b(?:' + ($sorted -join '|') + ')(?=\s*\()'
    $oldJson = ConvertTo-Json $regex -Compress
    $newJson = ConvertTo-Json $newRegex -Compress
    $newRaw = $raw.Replace($oldJson, $newJson)
    if ($newRaw -eq $raw) {
        throw "update failed: could not locate the builtin-call regex in the raw JSON"
    }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText((Resolve-Path -LiteralPath $Grammar).Path, $newRaw, $utf8NoBom)
    Write-Host "Updated $Grammar from the catalog."
    exit 0
}

exit 1
