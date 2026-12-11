# Local full-library Essentia Guidance preparation

This does not change the analyser, worker or SQLite schema. Use the existing verified local scanner and original native worker (keep all adjacent DLLs and manifest), and independently acquired models. No new binaries or model redistribution; current analyser public native package gate remains BLOCKED. Model download script is separate, not invoked by launcher. Never download an old unapproved development ZIP.

The launcher defaults to preflight only. Supply actual local paths explicitly, including the UNC music root matching root-relative TracksV2.File identities and read-only Bliss database. Output is a new dedicated local directory, outside models/music/binaries. --workers auto and --threads 1, below-normal priority, Genre and Mood only, no max-new cap unless requested. -Run starts scan, -Resume explicitly reuses this same dedicated sidecar (scanner's normal model/size/mtime cache checks apply). A cooperative local lock prevents two launcher instances sharing output; do not run another scanner against it. Nonzero exit may leave valid committed rows and must not be reported as a completed scan; inspect and resolve errors before resuming. No arbitrary assumed NAS address, no queue or production server changes.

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

Audit is read-only and reports aggregate structural coverage and fingerprint counts; no track keys, ratings, paths or model scores. It is not a source-byte/current audio/model-label attestation. Require closed SQLite without companion files and <2 GiB current provider cap before manually importing. Actual library count, throughput and remaining disk space must be checked locally; no scan has been run by CI. Partial coverage is acceptable in the experimental provider; no claim that scanning completed all tracks just because an audit succeeds. Keep output private and retain source provenance.
