<#
.SYNOPSIS
    Nova benchmark harness — runs bench/*.nova on a baseline and candidate nova.exe,
    reports median timings + speedup, verifies identical output, writes bench/RESULTS.md.

.DESCRIPTION
    PowerShell 5.1 compatible. No external tools required.

.PARAMETER Runs
    Number of timed runs per benchmark per executable (default 3).

.PARAMETER Baseline
    Path to baseline nova executable. If missing, only the candidate is timed.

.PARAMETER Candidate
    Path to candidate nova executable. Missing candidate is a fatal error.

.PARAMETER BenchDir
    Directory containing *.nova benchmark programs. Defaults to ..\bench relative to this script.

.PARAMETER Json
    Emit a single JSON object to stdout instead of the console table.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\bench.ps1
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\bench.ps1 -Runs 5 -Json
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

# ---- defaults / validation --------------------------------------------------

if ($Runs -lt 1) { $Runs = 1 }

$scriptDir = $PSScriptRoot
if ([string]::IsNullOrEmpty($scriptDir)) {
    $scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Definition
}
if ([string]::IsNullOrEmpty($BenchDir)) {
    $BenchDir = Join-Path (Split-Path -Parent $scriptDir) "bench"
}
if ([string]::IsNullOrEmpty($Candidate)) {
    $Candidate = Join-Path (Split-Path -Parent $scriptDir) "target\release\nova.exe"
}

function Write-Stderr {
    param([string]$Message)
    [Console]::Error.WriteLine($Message)
}

function Resolve-FullPath {
    param([string]$Path)
    if ([string]::IsNullOrEmpty($Path)) { return $Path }
    try {
        return [System.IO.Path]::GetFullPath($Path)
    } catch {
        return $Path
    }
}

if (-not (Test-Path -LiteralPath $Candidate -PathType Leaf)) {
    Write-Stderr ("error: candidate executable not found: {0}" -f $Candidate)
    Write-Stderr "       build it with 'cargo build --release' or pass -Candidate <path>"
    exit 1
}
if (-not (Test-Path -LiteralPath $BenchDir -PathType Container)) {
    Write-Stderr ("error: bench directory not found: {0}" -f $BenchDir)
    exit 1
}

$baselinePath = Resolve-FullPath $Baseline
$candidatePath = Resolve-FullPath $Candidate
$benchDirPath = Resolve-FullPath $BenchDir
$hasBaseline = $false
if (-not [string]::IsNullOrEmpty($baselinePath)) {
    if (Test-Path -LiteralPath $baselinePath -PathType Leaf) {
        $hasBaseline = $true
    }
}

$inv = [System.Globalization.CultureInfo]::InvariantCulture

function Round1 {
    param([double]$Value)
    return [math]::Round($Value, 1)
}

function Fmt1 {
    param([double]$Value)
    return ([math]::Round($Value, 1)).ToString("F1", $inv)
}

function Get-Median {
    param([double[]]$Values)
    if ($null -eq $Values -or $Values.Count -eq 0) { return 0.0 }
    $sorted = @($Values | Sort-Object)
    $n = $sorted.Count
    if (($n % 2) -eq 1) {
        return [double]$sorted[[int](($n - 1) / 2)]
    }
    $a = [double]$sorted[[int]($n / 2 - 1)]
    $b = [double]$sorted[[int]($n / 2)]
    return ($a + $b) / 2.0
}

function Invoke-NovaBench {
    param(
        [string]$Exe,
        [string]$File,
        [int]$Count
    )
    $times = New-Object System.Collections.Generic.List[double]
    $outputs = New-Object System.Collections.Generic.List[string]
    $lastExit = 0
    for ($i = 0; $i -lt $Count; $i++) {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $raw = & $Exe run $File 2>&1
        $sw.Stop()
        $lastExit = $LASTEXITCODE
        $times.Add($sw.Elapsed.TotalMilliseconds)
        $text = (($raw | ForEach-Object { $_.ToString() }) -join "`n").Trim()
        $outputs.Add($text)
    }
    # Use the final run's output as the canonical output (programs are deterministic).
    $outText = ""
    if ($outputs.Count -gt 0) { $outText = $outputs[$outputs.Count - 1] }
    return [pscustomobject]@{
        Times    = $times.ToArray()
        Output   = $outText
        ExitCode = $lastExit
    }
}

function Get-ToolVersion {
    param([string]$Exe)
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { return "n/a" }
    try {
        $v = & $Exe version 2>&1
        $text = (($v | ForEach-Object { $_.ToString() }) -join " ").Trim()
        if ([string]::IsNullOrEmpty($text)) { return "n/a" }
        return $text
    } catch {
        return "n/a"
    }
}

function Get-ShortHash {
    param([string]$Path)
    try {
        $h = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
        return $h.Substring(0, 12).ToLower()
    } catch {
        return "n/a"
    }
}

# ---- discover benchmarks ----------------------------------------------------

$benchFiles = @(Get-ChildItem -LiteralPath $benchDirPath -Filter "*.nova" -File | Sort-Object Name)
if ($benchFiles.Count -eq 0) {
    Write-Stderr ("warning: no *.nova benchmarks found in {0}" -f $benchDirPath)
}

# ---- run --------------------------------------------------------------------

$results = New-Object System.Collections.Generic.List[object]

foreach ($bf in $benchFiles) {
    $name = $bf.BaseName

    $baseRuns = @()
    $baseMedian = $null
    $baseOut = $null
    $baseExit = $null
    if ($hasBaseline) {
        $b = Invoke-NovaBench -Exe $baselinePath -File $bf.FullName -Count $Runs
        $baseRuns = @($b.Times)
        $baseMedian = Get-Median -Values ([double[]]$baseRuns)
        $baseOut = $b.Output
        $baseExit = $b.ExitCode
        if ($baseExit -ne 0) {
            Write-Warning ("baseline exited with code {0} on {1}" -f $baseExit, $bf.Name)
        }
    }

    $c = Invoke-NovaBench -Exe $candidatePath -File $bf.FullName -Count $Runs
    $candRuns = @($c.Times)
    $candMedian = Get-Median -Values ([double[]]$candRuns)
    $candOut = $c.Output
    $candExit = $c.ExitCode
    if ($candExit -ne 0) {
        Write-Warning ("candidate exited with code {0} on {1}" -f $candExit, $bf.Name)
    }

    $outputMatch = $null
    $outputLabel = "n/a"
    if ($hasBaseline) {
        if ($baseOut -ceq $candOut) {
            $outputMatch = $true
            $outputLabel = "ok"
        } else {
            $outputMatch = $false
            $outputLabel = "MISMATCH"
            Write-Warning ("output MISMATCH for {0}: baseline='{1}' candidate='{2}'" -f $bf.Name, $baseOut, $candOut)
        }
    }

    $speedup = $null
    $speedupLabel = "n/a"
    if ($hasBaseline -and $null -ne $baseMedian -and $null -ne $candMedian) {
        if ($candMedian -gt 0.0) {
            $speedup = [math]::Round([double]$baseMedian / [double]$candMedian, 4)
            $speedupLabel = ([double]$speedup).ToString("F2", $inv) + "x"
        }
    }

    $results.Add([pscustomobject]@{
        Name         = $name
        File         = $bf.Name
        BaseRuns     = $baseRuns
        CandRuns     = $candRuns
        BaseMedian   = $baseMedian
        CandMedian   = $candMedian
        Speedup      = $speedup
        OutputMatch  = $outputMatch
        OutputLabel  = $outputLabel
        BaseOutput   = $baseOut
        CandOutput   = $candOut
        BaseExit     = $baseExit
        CandExit     = $candExit
    })
}

# ---- metadata ---------------------------------------------------------------

$timestamp = (Get-Date).ToString("yyyy-MM-ddTHH:mm:sszzz", $inv)
$baseVersion = "n/a"
$baseSize = "n/a"
$baseHash = "n/a"
if ($hasBaseline) {
    $baseVersion = Get-ToolVersion -Exe $baselinePath
    try { $baseSize = ([System.IO.FileInfo]::new($baselinePath)).Length.ToString($inv) } catch { $baseSize = "n/a" }
    $baseHash = Get-ShortHash -Path $baselinePath
}
$candVersion = Get-ToolVersion -Exe $candidatePath
$candSize = "n/a"
try { $candSize = ([System.IO.FileInfo]::new($candidatePath)).Length.ToString($inv) } catch { $candSize = "n/a" }
$candHash = Get-ShortHash -Path $candidatePath

# ---- markdown report --------------------------------------------------------

$md = New-Object System.Collections.Generic.List[string]
$md.Add("# Nova Benchmark Results")
$md.Add("")
$md.Add("- **Timestamp:** " + $timestamp)
$md.Add("- **Runs per benchmark:** " + $Runs)
$md.Add("- **Benchmark directory:** ``" + $benchDirPath + "``")
$md.Add("")
$md.Add("## Binaries")
$md.Add("")
$md.Add("| Role | Version | Size (bytes) | SHA-256 (12) | Path |")
$md.Add("|---|---|---|---|---|")
if ($hasBaseline) {
    $md.Add("| Baseline | " + $baseVersion + " | " + $baseSize + " | ``" + $baseHash + "`` | ``" + $baselinePath + "`` |")
} else {
    $md.Add("| Baseline | n/a | n/a | n/a | not found |")
}
$md.Add("| Candidate | " + $candVersion + " | " + $candSize + " | ``" + $candHash + "`` | ``" + $candidatePath + "`` |")
$md.Add("")
$md.Add("## Results (median ms)")
$md.Add("")
$md.Add("| Benchmark | Baseline ms | Candidate ms | Speedup | Output |")
$md.Add("|---|---:|---:|---:|---|")
foreach ($r in $results) {
    $bMs = "n/a"
    $cMs = Fmt1 -Value ([double]$r.CandMedian)
    if ($null -ne $r.BaseMedian) { $bMs = Fmt1 -Value ([double]$r.BaseMedian) }
    $sp = "n/a"
    if ($null -ne $r.Speedup) { $sp = ([double]$r.Speedup).ToString("F2", $inv) + "x" }
    $md.Add("| " + $r.Name + " | " + $bMs + " | " + $cMs + " | " + $sp + " | " + $r.OutputLabel + " |")
}
$md.Add("")
$md.Add("## Raw per-run timings")
$md.Add("")
$md.Add("<details>")
$md.Add("<summary>Per-run milliseconds (in execution order)</summary>")
$md.Add("")
$md.Add("| Benchmark | Baseline runs (ms) | Candidate runs (ms) |")
$md.Add("|---|---|---|")
foreach ($r in $results) {
    $br = "n/a"
    if ($r.BaseRuns.Count -gt 0) {
        $brParts = @()
        foreach ($x in $r.BaseRuns) { $brParts += (Fmt1 -Value ([double]$x)) }
        $br = $brParts -join ", "
    }
    $crParts = @()
    foreach ($x in $r.CandRuns) { $crParts += (Fmt1 -Value ([double]$x)) }
    $cr = $crParts -join ", "
    $md.Add("| " + $r.Name + " | " + $br + " | " + $cr + " |")
}
$md.Add("")
$md.Add("</details>")
$md.Add("")
$md.Add("## Output verification")
$md.Add("")
foreach ($r in $results) {
    $bShow = "n/a"
    if ($null -ne $r.BaseOutput) { $bShow = $r.BaseOutput.Replace("`r", "").Replace("`n", " / ") }
    $cShow = $r.CandOutput.Replace("`r", "").Replace("`n", " / ")
    $md.Add("- **" + $r.Name + "** (" + $r.OutputLabel + "): baseline = ``" + $bShow + "``; candidate = ``" + $cShow + "``")
}
$md.Add("")

$reportPath = Join-Path $benchDirPath "RESULTS.md"
try {
    [System.IO.File]::WriteAllLines($reportPath, $md.ToArray(), (New-Object System.Text.UTF8Encoding($false)))
} catch {
    Write-Warning ("failed to write report {0}: {1}" -f $reportPath, $_.Exception.Message)
}

# ---- console / json output --------------------------------------------------

if ($Json) {
    $benchJson = @()
    foreach ($r in $results) {
        $bMs = $null
        if ($null -ne $r.BaseMedian) { $bMs = Round1 -Value ([double]$r.BaseMedian) }
        $cMs = Round1 -Value ([double]$r.CandMedian)
        $obj = [ordered]@{
            name          = $r.Name
            baseline_ms   = $bMs
            candidate_ms  = $cMs
            speedup       = $r.Speedup
            output_match  = $r.OutputMatch
            runs_base     = @($r.BaseRuns)
            runs_cand     = @($r.CandRuns)
        }
        $benchJson += $obj
    }
    $payload = [ordered]@{
        timestamp   = $timestamp
        runs        = $Runs
        benchmarks  = $benchJson
    }
    $jsonText = $payload | ConvertTo-Json -Depth 6
    Write-Output $jsonText
} else {
    $rows = New-Object System.Collections.Generic.List[object]
    $wName = 9
    $wBase = 11
    $wCand = 12
    $wSpd = 8
    $wOut = 6
    foreach ($r in $results) {
        $bMs = "n/a"
        if ($null -ne $r.BaseMedian) { $bMs = Fmt1 -Value ([double]$r.BaseMedian) }
        $cMs = Fmt1 -Value ([double]$r.CandMedian)
        $sp = "n/a"
        if ($null -ne $r.Speedup) { $sp = ([double]$r.Speedup).ToString("F2", $inv) + "x" }
        $row = [pscustomobject]@{
            Name = [string]$r.Name
            Base = [string]$bMs
            Cand = [string]$cMs
            Spd  = [string]$sp
            Out  = [string]$r.OutputLabel
        }
        if ($row.Name.Length -gt $wName) { $wName = $row.Name.Length }
        if ($row.Base.Length -gt $wBase) { $wBase = $row.Base.Length }
        if ($row.Cand.Length -gt $wCand) { $wCand = $row.Cand.Length }
        if ($row.Spd.Length -gt $wSpd) { $wSpd = $row.Spd.Length }
        if ($row.Out.Length -gt $wOut) { $wOut = $row.Out.Length }
        $rows.Add($row)
    }
    $fmt = "{0,-" + $wName + "}  {1," + $wBase + "}  {2," + $wCand + "}  {3," + $wSpd + "}  {4,-" + $wOut + "}"
    $header = $fmt -f "Name", "Baseline", "Candidate", "Speedup", "Output"
    $sep = ("-" * $wName) + "  " + ("-" * $wBase) + "  " + ("-" * $wCand) + "  " + ("-" * $wSpd) + "  " + ("-" * $wOut)
    Write-Output $header
    Write-Output $sep
    foreach ($row in $rows) {
        Write-Output ($fmt -f $row.Name, $row.Base, $row.Cand, $row.Spd, $row.Out)
    }
    Write-Output ""
    Write-Output ("report: {0}" -f $reportPath)
}
exit 0
