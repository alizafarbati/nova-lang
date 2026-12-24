<#
.SYNOPSIS
    Nova v0.5 benchmark harness - bench\v4\*.nova on baseline (default v0.3.0) vs candidate (v0.5.0).
.DESCRIPTION
    Medians, speedups, geometric mean, output equality check. Writes bench\RESULTS_V04.md.
    Exit 1 on any output mismatch or failing benchmark. PowerShell 5.1 compatible.

    The bench\v4 set exercises v0.4/v0.5 features (match, import, try/catch, closures,
    higher-order functions, regex). An older baseline binary that cannot parse a bench is
    reported as "n/a" for that row instead of FAIL - only the candidate must run every bench.
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\bench_v4.ps1 -Runs 3
#>
[CmdletBinding()]
param(
    [int]$Runs = 3,
    [string]$Baseline = "D:\Temp\opencode\swarm3\baseline\nova-v0.3.exe",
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
if ([string]::IsNullOrEmpty($BenchDir)) { $BenchDir = Join-Path $root "bench\v4" }
if ([string]::IsNullOrEmpty($Candidate)) { $Candidate = Join-Path $root "target\release\nova.exe" }

$inv = [System.Globalization.CultureInfo]::InvariantCulture
function Fmt1([double]$v) { return ([math]::Round($v, 1)).ToString("F1", $inv) }
function Get-Median([double[]]$vals) {
    if ($null -eq $vals -or $vals.Count -eq 0) { return 0.0 }
    $s = @($vals | Sort-Object)
    $n = $s.Count
    if (($n % 2) -eq 1) { return [double]$s[[int](($n - 1) / 2)] }
    return ([double]$s[[int]($n / 2 - 1)] + [double]$s[[int]($n / 2)]) / 2.0
}

if (-not (Test-Path -LiteralPath $Candidate -PathType Leaf)) { [Console]::Error.WriteLine("error: candidate not found: $Candidate"); exit 1 }
if (-not (Test-Path -LiteralPath $BenchDir -PathType Container)) { [Console]::Error.WriteLine("error: bench dir not found: $BenchDir"); exit 1 }
$hasBaseline = Test-Path -LiteralPath $Baseline -PathType Leaf

function Invoke-Bench([string]$exe, [string]$file, [int]$count) {
    $times = New-Object System.Collections.Generic.List[double]
    $last = ""
    $exit = 0
    for ($i = 0; $i -lt $count; $i++) {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        # PS 5.1: with ErrorActionPreference=Stop a native exe writing to stderr would
        # abort the script, so relax it just for the invocation and read $LASTEXITCODE.
        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        $raw = & $exe run $file 2>&1
        $ErrorActionPreference = $prevEap
        $sw.Stop()
        $exit = $LASTEXITCODE
        $times.Add($sw.Elapsed.TotalMilliseconds)
        $last = ((@($raw) | ForEach-Object { [string]$_ }) -join "`n").Trim()
    }
    return [pscustomobject]@{ Times = $times.ToArray(); Output = $last; Exit = $exit }
}

$files = @(Get-ChildItem -LiteralPath $BenchDir -Filter "*.nova" -File | Sort-Object Name)
$results = New-Object System.Collections.Generic.List[object]
$failed = 0
$unsupported = 0

foreach ($f in $files) {
    $name = $f.BaseName
    $c = Invoke-Bench -exe $Candidate -file $f.FullName -count $Runs
    $cMed = Get-Median -vals ([double[]]$c.Times)
    $bMed = $null; $ok = $null; $speed = $null; $sup = $false
    if ($hasBaseline) {
        $b = Invoke-Bench -exe $Baseline -file $f.FullName -count $Runs
        if ($b.Exit -ne 0) {
            # Old baseline binary cannot run this bench (v0.4/v0.5 feature) - not a candidate failure.
            $sup = $true
            $unsupported++
            Write-Warning ("n/a  {0}: baseline exited {1} (feature not supported by baseline)" -f $name, $b.Exit)
        } else {
            $bMed = Get-Median -vals ([double[]]$b.Times)
            $ok = ($b.Output -ceq $c.Output) -and ($c.Exit -eq 0)
            if (-not $ok) { $failed++; Write-Warning ("FAIL {0}: output mismatch or non-zero exit" -f $name) }
            if ($cMed -gt 0) { $speed = [math]::Round([double]$bMed / [double]$cMed, 4) }
        }
    }
    if ($c.Exit -ne 0) { $failed++; $ok = $false; Write-Warning ("FAIL {0}: candidate exited {1}" -f $name, $c.Exit) }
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
$md.Add("# Nova v0.5 Benchmark Results (bench/v4)")
$md.Add("")
$md.Add("- **Timestamp:** $ts")
$md.Add("- **Runs per benchmark:** $Runs (median reported)")
$md.Add("- **Baseline:** ``$Baseline``" + $(if ($hasBaseline) { " (" + ((& $Baseline version 2>&1) -join " ").Trim() + ")" } else { " (missing)" }))
$md.Add("- **Candidate:** ``$Candidate`` (" + ((& $Candidate version 2>&1) -join " ").Trim() + ")")
if ($null -ne $geomean) { $md.Add("- **Geometric mean speedup:** " + ("{0:F2}" -f $geomean) + "x") }
$md.Add("")
$md.Add("| Benchmark | Base ms | Cand ms | Speedup | Output |")
$md.Add("|---|---:|---:|---:|---|")
foreach ($r in $results) {
    $b = "n/a"; if ($null -ne $r.Base) { $b = Fmt1 $r.Base }
    $s = "n/a"; if ($null -ne $r.Speed) { $s = ([double]$r.Speed).ToString("F2", $inv) + "x" }
    $o = "n/a"; if ($null -ne $r.Ok) { if ($r.Ok) { $o = "ok" } else { $o = "FAIL" } }
    $md.Add("| " + $r.Name + " | " + $b + " | " + (Fmt1 $r.Cand) + " | " + $s + " | " + $o + " |")
}
$md.Add("")
if ($unsupported -gt 0) {
    $md.Add(("n/a = baseline could not run this benchmark ({0} row(s)); the baseline binary predates the v0.4/v0.5 feature it exercises. The candidate ran it successfully." -f $unsupported))
    $md.Add("")
}
$md.Add("## Outputs (candidate)")
$md.Add("")
foreach ($r in $results) {
    $md.Add("- **" + $r.Name + ":** ``" + $r.Out.Replace("`r", "").Replace("`n", " / ") + "``")
}
$md.Add("")
$report = Join-Path $root "bench\RESULTS_V04.md"
[System.IO.File]::WriteAllLines($report, $md.ToArray(), (New-Object System.Text.UTF8Encoding($false)))

if ($Json) {
    $arr = @()
    foreach ($r in $results) {
        $arr += [ordered]@{ name = $r.Name; baseline_ms = $(if ($null -ne $r.Base) { [math]::Round([double]$r.Base, 1) } else { $null }); candidate_ms = [math]::Round([double]$r.Cand, 1); speedup = $r.Speed; ok = $r.Ok; baseline_unsupported = $r.Unsupported }
    }
    $payload = [ordered]@{ timestamp = $ts; runs = $Runs; geomean = $geomean; failed = $failed; unsupported = $unsupported; benches = $arr }
    Write-Output ($payload | ConvertTo-Json -Depth 5)
} else {
    Write-Output ("{0,-14} {1,10} {2,10} {3,9}  {4}" -f "Name", "Base ms", "Cand ms", "Speedup", "Output")
    Write-Output ("-" * 56)
    foreach ($r in $results) {
        $b = "n/a"; if ($null -ne $r.Base) { $b = Fmt1 $r.Base }
        $s = "n/a"; if ($null -ne $r.Speed) { $s = ([double]$r.Speed).ToString("F2", $inv) + "x" }
        $o = "n/a"; if ($null -ne $r.Ok) { if ($r.Ok) { $o = "ok" } else { $o = "FAIL" } }
        Write-Output ("{0,-14} {1,10} {2,10} {3,9}  {4}" -f $r.Name, $b, (Fmt1 $r.Cand), $s, $o)
    }
    Write-Output ""
    if ($null -ne $geomean) { Write-Output ("geomean: {0:F2}x" -f $geomean) }
    Write-Output ("report: {0}" -f $report)
}
if ($failed -gt 0) { exit 1 }
exit 0
