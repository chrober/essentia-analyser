# Native decoder warning guard (experimental)

The historical EFW1 worker emits AudioLoader warnings to shared stderr but can
still return a successful Mel response. The scan consequently persisted vectors
without a quality observation. Do not equate warning-free decoding with
perceptual/model validation.

Opt in with `--decoder-warning-policy reject` on scan-features or analyze-features.
`accept` explicitly allows the warned result. Both require the original native
backend. Omission preserves legacy persistent-worker behavior. For exact warning
attribution with the existing EFW1 executable, each guarded song gets a fresh
child process; ONNX sessions and fixed Rust worker scheduling remain persistent.
Both stdout and stderr must reach EOF and the process must exit successfully
within the existing deadline. stderr is drained concurrently; log-line memory
is bounded, raw log text is not retained. The guard counts AudioLoader warning
and error lines (including known send/receive/read errors), not every possible
codec malfunction, and counts startup/shutdown lines conservatively. It is not
a proof of complete audio decoding. No upstream C++ or DLL replacement needed.

* reject: warning count >0 fails before ONNX inference, no new feature vector.
  A typed error is recorded by the scan writer under the exact track and model
  keys; an old row with that same guarded key is invalidated. Other model keys
  and source databases are untouched. Rejected attempts count toward max-errors
  and remain pending for a subsequent run.
* accept: records a clean or accepted observation atomically with the feature
  rows and prints track-specific warning counts. The JSON scan summary includes
  decoder_rejected and decoder_warned_accepted. Other failures remain failures.
* Standalone analyze-features emits a typed failure on rejection; rejected
  attempt persistence is currently scan-only.

Both guarded policies have distinct versioned preprocessing identities (the
DSP mathematics has not changed). Historical records cannot count as guarded
or be skipped. Use a new output DB (e.g. essentia-guarded.db), keep the old DB
as an experimental snapshot. The additive feature_decode_diagnostics table
retains the latest observed result per exact track/model/fingerprint. It is not
an append-only audit history. Existing SQLite-v3 readers can read feature rows;
consumers must pin the intended guarded model fingerprint. Reopening with older
scanner source that refuses extra tables is not supported. No schema-version
bump, no automatic modification of original audio or Bliss DB. A reject
observation records queued stat rather than a verified post-analysis hash.

Example diagnostic query:
```sql
SELECT track_file, model_id, status, warning_count, observed_at
FROM feature_decode_diagnostics
WHERE status <> 'clean'
ORDER BY track_file, model_id;
```

Retry a rejected track by running the same guarded scan again (optionally with
--only-track and the exact Bliss key). Legacy rows cannot be retroactively
classified as clean. For NAS vs SSD comparisons use identical file bytes,
isolated sidecars, and single vs multiple workers. The source-stability guard
also performs original-file pre/post SHA256, adding I/O. Benchmark the per-track
child startup overhead before a full collection run; the persistent worker
protocol can gain an explicit diagnostic field and boundary in future.

No public binary artifact upload or license/distribution policy changes. Real
worker behavior and Windows/NAS throughput require local verification; synthetic
C++ fixture tests deliberately emit stderr after stdout to exercise attribution.
