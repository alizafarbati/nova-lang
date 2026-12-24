<#
.SYNOPSIS
    Runs every Nova example that has a recorded expected output and diffs stdout.

.DESCRIPTION
    For each examples\expected\<name>.out file this script runs:
        & $Exe run "examples\<name>.nova"
    captures stdout, normalizes CRLF line endings, trims trailing whitespace on
    both sides (TrimEnd) and compares the two texts. It prints
    "PASS <name>" or "FAIL <name>" (with the first differing line on failure)
    and a final "<n> passed, <m> failed" summary. Exits 1 if anything failed.

.PARAMETER Exe
    Path to the Nova executable. Defaults to the release build in the project.

.PARAMETER Verbose
    Prints extra detail (line counts, timing) for each example.

.EXAMPLE
    .\examples\run_all.ps1
    .\examples\run_all.ps1 -Exe D:\Temp\opencode\swarm\baseline\nova-baseline.exe
    .\examples\run_all.ps1 -Verbose
#>
param(
    [string]$Exe = "",
    [switch]$Verbose
)

$ErrorActionPreference = "Stop"

# Decode child stdout as UTF-8 regardless of the host code page: CI runners
# default to an OEM code page, which garbles non-ASCII output (e.g. the "·"
# in examples\expected\report_gen.out). Reading uses [Console]::OutputEncoding.
try { [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false) } catch {}

# Resolve everything relative to the script location (examples\run_all.ps1).
$scriptDir = $PSScriptRoot
if ((Split-Path -Leaf $scriptDir) -ieq "examples") {
    $projectRoot = Split-Path -Parent $scriptDir
    $examplesDir = $scriptDir
} else {
    $projectRoot = $scriptDir
    $examplesDir = Join-Path $scriptDir "examples"
}
$expectedDir = Join-Path $examplesDir "expected"

if ([string]::IsNullOrEmpty($Exe)) { $Exe = Join-Path $projectRoot "target\release\nova.exe" }

Set-Location -LiteralPath $projectRoot

if (-not (Test-Path -LiteralPath $Exe)) {
    Write-Host "ERROR: nova executable not found: $Exe"
    exit 1
}
if (-not (Test-Path -LiteralPath $expectedDir)) {
    Write-Host "ERROR: expected output directory not found: $expectedDir"
    exit 1
}

function Normalize([string]$s) {
    if ($null -eq $s) { return "" }
    $t = $s -replace "`r`n", "`n"
    $t = $t -replace "`r", "`n"
    return $t.TrimEnd()
}

$passed = 0
$failed = 0
$files = @(Get-ChildItem -LiteralPath $expectedDir -Filter "*.out" | Sort-Object Name)

foreach ($f in $files) {
    $name = [System.IO.Path]::GetFileNameWithoutExtension($f.Name)
    $novaPath = Join-Path $examplesDir ($name + ".nova")
    $relNova = "examples\" + $name + ".nova"
    if (-not (Test-Path -LiteralPath $novaPath)) {
        Write-Host ("FAIL {0}  (missing example: {1})" -f $name, $relNova)
        $failed++
        continue
    }

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $raw = & $Exe run $relNova
    $exitCode = $LASTEXITCODE
    $sw.Stop()

    $actualText = Normalize ((@($raw) | ForEach-Object { [string]$_ }) -join "`n")
    $expectedText = Normalize ([System.IO.File]::ReadAllText($f.FullName))

    if ($exitCode -ne 0) {
        Write-Host ("FAIL {0}  (exit code {1})" -f $name, $exitCode)
        if ($Verbose) {
            Write-Host ("     {0} ms" -f $sw.ElapsedMilliseconds)
        }
        $failed++
        continue
    }

    if ($actualText -ceq $expectedText) {
        Write-Host ("PASS {0}" -f $name)
        if ($Verbose) {
            $lineCount = ($expectedText -split "`n").Length
            Write-Host ("     {0} line(s), {1} ms" -f $lineCount, $sw.ElapsedMilliseconds)
        }
        $passed++
        continue
    }

    $expLines = $expectedText -split "`n"
    $actLines = $actualText -split "`n"
    $count = [Math]::Max($expLines.Length, $actLines.Length)
    $diffIdx = -1
    for ($i = 0; $i -lt $count; $i++) {
        $e = ""
        $a = ""
        if ($i -lt $expLines.Length) { $e = $expLines[$i] } else { $e = "<missing>" }
        if ($i -lt $actLines.Length) { $a = $actLines[$i] } else { $a = "<missing>" }
        if ($e -cne $a) {
            $diffIdx = $i
            break
        }
    }

    Write-Host ("FAIL {0}" -f $name)
    if ($diffIdx -ge 0) {
        if ($diffIdx -lt $expLines.Length) { $e = $expLines[$diffIdx] } else { $e = "<missing>" }
        if ($diffIdx -lt $actLines.Length) { $a = $actLines[$diffIdx] } else { $a = "<missing>" }
        Write-Host ("     first difference at line {0}" -f ($diffIdx + 1))
        Write-Host ("     expected: {0}" -f $e)
        Write-Host ("     actual:   {0}" -f $a)
    }
    if ($Verbose) {
        Write-Host ("     expected {0} line(s), got {1} line(s), {2} ms" -f $expLines.Length, $actLines.Length, $sw.ElapsedMilliseconds)
    }
    $failed++
}

Write-Host ("{0} passed, {1} failed" -f $passed, $failed)
if ($failed -gt 0) {
    exit 1
}
exit 0
