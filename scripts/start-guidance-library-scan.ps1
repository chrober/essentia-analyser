# Local-only scanner launcher. Never downloads or redistributes native code.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$Analyser,
    [Parameter(Mandatory=$true)][string]$Worker,
    [Parameter(Mandatory=$true)][string]$ModelsDir,
    [string]$BlissDb,
    [Parameter(Mandatory=$true)][string]$MusicRoot,
    [Parameter(Mandatory=$true)][string]$OutputDirectory,
    [string]$Workers = 'auto',
    [ValidateSet('accept','reject')][string]$DecoderWarningPolicy = 'accept',
    [ValidateSet('detailed','status','quiet')][string]$Progress = 'detailed',
    [ValidateSet('low','below-normal','normal','above-normal','high')][string]$Priority = 'below-normal',
    [switch]$ProgressEvents,
    [ValidateRange(1,100000)][int]$MaxErrors = 5,
    [ValidateRange(0,1000000)][int]$MaxNew = 0,
    [switch]$Run,
    [switch]$Resume,
    [string[]]$Exclude = @(),
    [switch]$RemoveMissing,
    [switch]$ReconcileMoved
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
function ExistingFile([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Required file missing: $Path" }
    (Get-Item -LiteralPath $Path).FullName
}
function ExistingDirectory([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) { throw "Required directory missing: $Path" }
    (Get-Item -LiteralPath $Path).FullName
}
$Analyser = ExistingFile $Analyser
$Worker = ExistingFile $Worker
$ModelsDir = ExistingDirectory $ModelsDir
if ($BlissDb) { $BlissDb = ExistingFile $BlissDb }
if (($RemoveMissing -or $ReconcileMoved) -and ($BlissDb -or $Exclude.Count -gt 0)) { throw 'Catalogue maintenance requires unrestricted filesystem discovery' }
if ($BlissDb -and $Exclude.Count -gt 0) { throw 'Exclude is filesystem-only' }
$MusicRoot = ExistingDirectory $MusicRoot
if ($Workers -notmatch '^(auto|[1-9][0-9]*)$') { throw 'Workers must be auto or a positive integer' }
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
foreach ($protected in @($MusicRoot, $ModelsDir, (Split-Path -Parent $Analyser), (Split-Path -Parent $Worker))) {
    $prefix = $protected.TrimEnd('\','/') + [IO.Path]::DirectorySeparatorChar
    if ($OutputDirectory.Equals($protected, [StringComparison]::OrdinalIgnoreCase) -or
        $OutputDirectory.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Use a separate local output directory outside music, models and executable directories'
    }
}
if ($OutputDirectory.StartsWith('\\')) { throw 'Use a local output directory, not a network share' }
$Db = Join-Path $OutputDirectory 'essentia-features.sqlite'
if ($BlissDb -and $Db.Equals($BlissDb, [StringComparison]::OrdinalIgnoreCase)) { throw 'Output cannot be Bliss database' }
if (Test-Path -LiteralPath $OutputDirectory) {
    $item = Get-Item -LiteralPath $OutputDirectory
    if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Output directory must not be a junction or symlink'
    }
}
foreach ($name in @(
    'discogs-effnet-bsdynamic-1.onnx',
    'mtg_jamendo_genre-discogs-effnet-1.onnx',
    'mtg_jamendo_genre-discogs-effnet-1.json',
    'mtg_jamendo_moodtheme-discogs-effnet-1.onnx',
    'mtg_jamendo_moodtheme-discogs-effnet-1.json'
)) {
    $file = ExistingFile (Join-Path $ModelsDir $name)
    if ((Get-Item -LiteralPath $file).Length -eq 0) { throw "Empty model: $file" }
}
if (Test-Path -LiteralPath $Db) {
    $item = Get-Item -LiteralPath $Db
    if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Existing sidecar must be a regular file'
    }
    if (-not $Resume) { throw 'Sidecar already exists. Use -Resume only for this dedicated analysis DB.' }
} elseif ($Resume) { throw 'Cannot resume: dedicated analysis DB does not exist' }
# Scanner owns worker startup and dependency manifest checks. Help is read-only.
$helpText = (& $Analyser scan-features --help | Out-String)
if ($LASTEXITCODE -ne 0) { throw 'Analyser CLI smoke failed' }
foreach ($flag in @('--bliss-db','--source-root','--models-dir','--essentia-worker','--workers','--priority','--max-errors','--decoder-warning-policy','--progress','--progress-events','--reanalyse','--allow-profile-migration','--json')) {
    if (-not $helpText.Contains($flag)) { throw "Incompatible analyser: missing $flag" }
}
if (-not $BlissDb -and -not $helpText.Contains("--exclude")) { throw "Analyser build does not support filesystem discovery" }
if ($ReconcileMoved -and -not $helpText.Contains("--reconcile-moved")) { throw "Analyser build does not support move reconciliation" }
if ($RemoveMissing -and -not $helpText.Contains("--remove-missing")) { throw "Analyser build does not support missing cleanup" }
Write-Host "=== VERIFIED LOCAL PREREQUISITES ==="
Write-Host "Target: $Db"
if ($BlissDb) { Write-Host "Catalogue: $BlissDb" } else { Write-Host "Catalogue: filesystem ($MusicRoot)" }
Write-Host "Heads: genre,moodtheme; backend: original Essentia; workers: $Workers"
Write-Host "Decoder: $DecoderWarningPolicy; progress: $Progress; priority: $Priority"
Write-Host "Incremental only: no reanalysis or profile migration authorized"
Write-Host "Analyser SHA-256: $((Get-FileHash -LiteralPath $Analyser -Algorithm SHA256).Hash)"
Write-Host "Worker SHA-256: $((Get-FileHash -LiteralPath $Worker -Algorithm SHA256).Hash)"
if (-not $Run) {
    Write-Host 'Preflight only. No database or scan started. Add -Run to start.'
    return
}
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$leasePath = Join-Path $OutputDirectory 'local-scan.lock'
$lease = [IO.File]::Open($leasePath, [IO.FileMode]::OpenOrCreate,
    [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
try {
    # Recheck after acquiring the cooperative single-launcher lock.
    if ((Test-Path -LiteralPath $Db) -ne [bool]$Resume) { throw 'Sidecar existence changed; refusing scan' }
    $arguments = @(
        'scan-features','--db',$Db,
        '--models-dir',$ModelsDir,'--models','genre,moodtheme',
        '--source-root',$MusicRoot,'--audio-backend','essentia',
        '--essentia-worker',$Worker,'--workers',$Workers,'--threads','1',
        '--priority',$Priority,'--max-errors',"$MaxErrors",'--json',
        '--decoder-warning-policy',$DecoderWarningPolicy,'--progress',$Progress
    )
    if ($BlissDb) { $arguments += @('--bliss-db',$BlissDb) }
    foreach ($entry in $Exclude) { $arguments += @('--exclude',$entry) }
    if ($ReconcileMoved) { $arguments += '--reconcile-moved' }
    if ($RemoveMissing) { $arguments += '--remove-missing' }
    if ($MaxNew -gt 0) { $arguments += @('--max-new',"$MaxNew") }
    $stamp = [Guid]::NewGuid().ToString('N')
    $log = Join-Path $OutputDirectory "scan-$stamp.json"
    if ($ProgressEvents) {
        $events = Join-Path $OutputDirectory "scan-$stamp.jsonl"
        $arguments += @('--progress-events', $events)
        Write-Host "Private scan events: $events"
    }
    & $Analyser @arguments | Tee-Object -FilePath $log
    $scanExit = $LASTEXITCODE
    Write-Host "Private scan summary: $log"
    if ($scanExit -ne 0) {
        throw "Scan reported failures (exit $scanExit). Successful committed rows remain; inspect diagnostics before resuming."
    }
    if (-not (Test-Path -LiteralPath $Db -PathType Leaf)) { throw 'No sidecar produced' }
    Write-Host "=== LOCAL SCAN FINISHED ==="
    Write-Host "Database: $Db"
    Write-Host 'Run the read-only guidance sidecar audit before publishing a completed generation.'
} finally {
    $lease.Dispose()
}
