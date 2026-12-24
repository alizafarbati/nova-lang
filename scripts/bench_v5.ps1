<#
.SYNOPSIS
    Nova v5 benchmark harness - bench\v5\*.nova on candidate (and optional baseline).
.DESCRIPTION
    Exercises the v0.6 feature set: structs, maps, closures/HOFs, match, try/catch
    happy path, imports, and the fmtx/json/regex/crypto/mathx builtins.

    Runs every benchmark N times, reports medians, verifies that all runs of a
    benchmark produce identical output, computes speedups against an optional
    baseline plus the geometric mean, and writes bench\RESULTS_V05.md.
    Exit 1 on any output mismatch, failing benchmark, or missing candidate exe.
    PowerShell 5.1 compatible.

    The baseline is optional. An older baseline binary that cannot parse a bench
    is reported as "n/a" for that row instead of FAIL - only the candidate must
    run every bench.
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\bench_v5.ps1 -Runs 3
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\bench_v5.ps1 -Runs 5 -Baseline D:\Temp\opencode\swarm7\baseline\nova-v06.exe -Json
#>
[CmdletBinding()]
param(
    [int]$Runs = 3,
    [string]$Baseline = "",
    [string]$Candidate = "",
    [string]$BenchDir = "",
    [switch]$Json
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = "Stop"
if ($Runs -lt 1) { $Runs = 1 }

$scriptDir = $PSScriptRoot
if ([string]::IsNullOrEmpty($scriptDir)) { $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Definition }
$root = Split-Path -Parent $scriptDir
if ([string]::IsNullOrEmpty($BenchDir)) { $BenchDir = Join-Path $root "bench\v5" }
if ([string]::IsNullOrEmpty($Candidate)) { $Candidate = Join-Path $root "target\release\nova.exe" }
$report = Join-Path (Split-Path -Parent $BenchDir) "RESULTS_V05.md"

$inv = [System.Globalization.CultureInfo]::InvariantCulture
function Fmt1([double]$v) { return ([math]::Round($v, 1)).ToString("F1", $inv) }
function Get-Median([double[]]$vals) {
    if ($null -eq $vals -or $vals.Count -eq 0) { return 0.0 }
    $s = @($vals | Sort-Object)
    $n = $s.Count
    if (($n % 2) -eq 1) { return [double]$s[[int](($n - 1) / 2)] }
    return ([double]$s[[int]($n / 2 - 1)] + [double]$s[[int]($n / 2)]) / 2.0
}
function Normalize([string]$s) { return (($s -replace "`r`n", "`n").Trim()) }
function Invoke-Exe([string]$exe, [string]$file) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    # PS 5.1: with ErrorActionPreference=Stop a native exe writing to stderr would
    # abort the script, so relax it just for the invocation and read $LASTEXITCODE.
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $raw = & $exe run $file 2>&1
    $ErrorActionPreference = $prevEap
    $sw.Stop()
    $out = Normalize ((@($raw) | ForEach-Object { [string]$_ }) -join "`n")
    return [pscustomobject]@{ Ms = $sw.Elapsed.TotalMilliseconds; Output = $out; Exit = $LASTEXITCODE }
}
function Invoke-Bench([string]$exe, [string]$file, [int]$count) {
    $times = New-Object System.Collections.Generic.List[double]
    $outputs = New-Object System.Collections.Generic.List[string]
    $exits = New-Object System.Collections.Generic.List[int]
    for ($i = 0; $i -lt $count; $i++) {
        $r = Invoke-Exe -exe $exe -file $file
        $times.Add($r.Ms)
        $outputs.Add($r.Output)
        $exits.Add($r.Exit)
    }
    $stable = $true
    for ($i = 1; $i -lt $outputs.Count; $i++) {
        if ($outputs[$i] -cne $outputs[0]) { $stable = $false }
    }
    return [pscustomobject]@{
        Times = $times.ToArray(); Outputs = $outputs.ToArray(); Exits = $exits.ToArray()
        Output = $outputs[0]; Exit = $exits[0]; Stable = $stable
    }
}

if (-not (Test-Path -LiteralPath $Candidate -PathType Leaf)) { [Console]::Error.WriteLine("error: candidate not found: $Candidate"); exit 1 }
if (-not (Test-Path -LiteralPath $BenchDir -PathType Container)) { [Console]::Error.WriteLine("error: bench dir not found: $BenchDir"); exit 1 }
$hasBaseline = $false
if (-not [string]::IsNullOrEmpty($Baseline)) {
    $hasBaseline = Test-Path -LiteralPath $Baseline -PathType Leaf
    if (-not $hasBaseline) { Write-Warning ("baseline not found, continuing without it: {0}" -f $Baseline) }
}

$files = @(Get-ChildItem -LiteralPath $BenchDir -Filter "*.nova" -File | Sort-Object Name)
if ($files.Count -eq 0) { [Console]::Error.WriteLine("error: no benchmarks in $BenchDir"); exit 1 }

$results = New-Object System.Collections.Generic.List[object]
$failed = 0
$unsupported = 0

foreach ($f in $files) {
    $name = $f.BaseName
    $c = Invoke-Bench -exe $Candidate -file $f.FullName -count $Runs
    $cMed = Get-Median -vals ([double[]]$c.Times)
    $ok = $c.Stable -and ($c.Exit -eq 0)
    if (-not $c.Stable) { $failed++; Write-Warning ("FAIL {0}: output differs between runs" -f $name) }
    if ($c.Exit -ne 0) { $failed++; Write-Warning ("FAIL {0}: candidate exited {1}" -f $name, $c.Exit) }

    $bMed = $null; $speed = $null; $sup = $false
    if ($hasBaseline) {
        $b = Invoke-Bench -exe $Baseline -file $f.FullName -count $Runs
        if ($b.Exit -ne 0) {
            # Old baseline binary cannot run this bench (v0.6 feature) - not a candidate failure.
            $sup = $true
            $unsupported++
            Write-Warning ("n/a  {0}: baseline exited {1} (feature not supported by baseline)" -f $name, $b.Exit)
        } else {
            $bMed = Get-Median -vals ([double[]]$b.Times)
            if (-not $b.Stable) { $failed++; $ok = $false; Write-Warning ("FAIL {0}: baseline output differs between runs" -f $name) }
            if ($b.Output -cne $c.Output) {
                $failed++; $ok = $false
                Write-Warning ("FAIL {0}: candidate output differs from baseline" -f $name)
            }
            if ($cMed -gt 0) { $speed = [math]::Round([double]$bMed / [double]$cMed, 4) }
        }
    }
    $results.Add([pscustomobject]@{ Name = $name; Base = $bMed; Cand = $cMed; Speed = $speed; Ok = $ok; Out = $c.Output; Unsupported = $sup })
}

$geomean = $null
if ($hasBaseline) {
    $logs = @()
    foreach ($r in $results) { if ($null -ne $r.Speed -and $r.Speed -gt 0) { $logs += [math]::Log([double]$r.Speed) } }
    if ($logs.Count -gt 0) {
        $sum = 0.0; foreach ($l in $logs) { $sum += $l }
        $geomean = [math]::Round([math]::Exp($sum / $logs.Count), 3)
    }
}

# ---- markdown report ----
$ts = (Get-Date).ToString("yyyy-MM-ddTHH:mm:sszzz", $inv)
$md = New-Object System.Collections.Generic.List[string]
$md.Add("# Nova v5 Benchmark Results (bench/v5)")
$md.Add("")
$md.Add("- **Timestamp:** $ts")
$md.Add("- **Runs per benchmark:** $Runs (median reported; every run's output checked for equality)")
$md.Add("- **Baseline:** ``$Baseline``" + $(if ($hasBaseline) { " (" + ((& $Baseline version 2>&1) -join " ").Trim() + ")" } else { " (none)" }))
$md.Add("- **Candidate:** ``$Candidate`` (" + ((& $Candidate version 2>&1) -join " ").Trim() + ")")
$md.Add("- **Feature set:** v0.6 - structs, maps, closures/HOFs, match, try/catch happy path, imports, fmtx/json/regex/crypto/mathx builtins")
if ($null -ne $geomean) { $md.Add("- **Geometric mean speedup:** " + ("{0:F2}" -f $geomean) + "x") }
$md.Add("")
$md.Add("| Benchmark | Base ms | Cand ms | Speedup | Output |")
$md.Add("|---|---:|---:|---:|---|")
foreach ($r in $results) {
    $b = "n/a"; if ($null -ne $r.Base) { $b = Fmt1 $r.Base }
    $s = "n/a"; if ($null -ne $r.Speed) { $s = ([double]$r.Speed).ToString("F2", $inv) + "x" }
    $o = "FAIL"; if ($r.Ok) { $o = "ok" }
    $md.Add("| " + $r.Name + " | " + $b + " | " + (Fmt1 $r.Cand) + " | " + $s + " | " + $o + " |")
}
$md.Add("")
if ($unsupported -gt 0) {
    $md.Add(("n/a = baseline could not run this benchmark ({0} row(s)); the baseline binary predates the v0.6 feature it exercises. The candidate ran it successfully." -f $unsupported))
    $md.Add("")
}
$md.Add("## Outputs (candidate, identical across $Runs run(s))")
$md.Add("")
foreach ($r in $results) {
    $md.Add("- **" + $r.Name + ":** ``" + $r.Out.Replace("`r", "").Replace("`n", " / ") + "``")
}
$md.Add("")
[System.IO.File]::WriteAllLines($report, $md.ToArray(), (New-Object System.Text.UTF8Encoding($false)))

if ($Json) {
    $arr = @()
    foreach ($r in $results) {
        $arr += [ordered]@{ name = $r.Name; baseline_ms = $(if ($null -ne $r.Base) { [math]::Round([double]$r.Base, 1) } else { $null }); candidate_ms = [math]::Round([double]$r.Cand, 1); speedup = $r.Speed; ok = $r.Ok; baseline_unsupported = $r.Unsupported; output = $r.Out }
    }
    $payload = [ordered]@{ timestamp = $ts; runs = $Runs; geomean = $geomean; failed = $failed; unsupported = $unsupported; benches = $arr }
    Write-Output ($payload | ConvertTo-Json -Depth 5)
} else {
    Write-Output ("{0,-14} {1,10} {2,10} {3,9}  {4}" -f "Name", "Base ms", "Cand ms", "Speedup", "Output")
    Write-Output ("-" * 56)
    foreach ($r in $results) {
        $b = "n/a"; if ($null -ne $r.Base) { $b = Fmt1 $r.Base }
        $s = "n/a"; if ($null -ne $r.Speed) { $s = ([double]$r.Speed).ToString("F2", $inv) + "x" }
        $o = "FAIL"; if ($r.Ok) { $o = "ok" }
        Write-Output ("{0,-14} {1,10} {2,10} {3,9}  {4}" -f $r.Name, $b, (Fmt1 $r.Cand), $s, $o)
    }
    Write-Output ""
    if ($null -ne $geomean) { Write-Output ("geomean: {0:F2}x" -f $geomean) }
    Write-Output ("report: {0}" -f $report)
}
if ($failed -gt 0) { exit 1 }
exit 0
