# Local full-library Essentia Guidance preparation

This does not change the analyser, worker or SQLite schema. Use the existing verified local scanner and original native worker (keep all adjacent DLLs and manifest), and independently acquired models. No new binaries or model redistribution; current analyser public native package gate remains BLOCKED. Model download script is separate, not invoked by launcher. Never download an old unapproved development ZIP.

The launcher defaults to preflight only. Supply actual local paths explicitly, including the UNC music root matching root-relative TracksV2.File identities and read-only Bliss database. Output is a new dedicated local directory, outside models/music/binaries. --workers auto and --threads 1, below-normal priority (configurable via `-Priority`), Genre and Mood only, no max-new cap unless requested. -Run starts scan, -Resume explicitly reuses this same dedicated sidecar (the current scanner's exact-profile gate and incremental source/attempt checks apply). A cooperative local lock prevents two launcher instances sharing output; do not run another scanner against it. The launcher requires the consolidated analyser CLI and explicitly defaults to `-DecoderWarningPolicy accept` (use `reject` only by choice). `-Progress detailed` remains the default; `status` and `quiet` are available. `-ProgressEvents` writes a private new JSONL event file. It never passes reanalysis or migration flags; an incompatible profile stops rather than implicitly rebuilding. Nonzero exit may leave valid committed rows and must not be reported as a completed scan; inspect and resolve errors before resuming. No arbitrary assumed NAS address, no queue or production server changes.

Example (replace paths with verified actual local prerequisites):
```powershell
$scan = @{
  Analyser = 'D:\LMS\essentia-analyser\target\release\essentia-analyser.exe'
  Worker = 'D:\LMS\verified-worker\essentia-worker.exe'
  ModelsDir = 'D:\LMS\verified-models'
  BlissDb = 'D:\LMS\bliss-mood-poc\bliss.db'
  MusicRoot = (Read-Host 'Actual Windows music root')
  OutputDirectory = 'D:\LMS\essentia-guidance-library'
}
& .\scripts\start-guidance-library-scan.ps1 @scan
# after verifying preflight:
& .\scripts\start-guidance-library-scan.ps1 @scan -Run
# later, only if resuming the same dedicated DB:
# & .\scripts\start-guidance-library-scan.ps1 @scan -Run -Resume
python scripts/audit_guidance_sidecar.py --db D:\LMS\essentia-guidance-library\essentia-features.sqlite --bliss-db D:\LMS\bliss-mood-poc\bliss.db
```

Audit v2 is read-only and reports aggregate structural coverage, fingerprint counts and exact matching successful producing-attempt links (track, head, fingerprint, stored source hash and stat). Legacy or unmatched provenance remains unknown, not clean; no track keys, ratings, paths or model scores. The matching link count is evidence of stored consistency, not a new verification of source bytes or suitability for Guidance. Use the analyser's diagnostic-report for detailed diagnostic taxonomy rather than duplicating it here. It is not a source-byte/current audio/model-label attestation. Require closed SQLite without companion files and <2 GiB current provider cap before manually importing. Actual library count, throughput and remaining disk space must be checked locally; no scan has been run by CI. Partial coverage is acceptable in the experimental provider; no claim that scanning completed all tracks just because an audit succeeds. Keep output private and retain source provenance.
