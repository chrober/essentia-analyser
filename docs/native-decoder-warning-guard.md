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
is bounded. Original individual lines (including duplicates) are retained, with
CR/LF delimiters removed and invalid UTF-8 replaced. AudioLoader warning/error
lines and all other native stderr lines (including raw FFmpeg messages) are
captured separately: up to 64 lines and 64 KiB of text per category per track.
Full line counts and omitted counts remain available even when text is capped.
A line exceeding 8192 bytes still fails the observation rather than silently
accepting it. Only terminal display escapes control characters. The guard counts AudioLoader warning
and error lines (including known send/receive/read errors), not every possible
codec malfunction, and counts startup/shutdown lines conservatively. It is not
a proof of complete audio decoding. No upstream C++ or DLL replacement needed.

* reject: warning count >0 fails before ONNX inference, no new feature vector.
  A typed error is recorded by the scan writer under the exact track and model
  keys; an old row with that same guarded key is invalidated. Other model keys
  and source databases are untouched. Rejected attempts count toward max-errors
  and remain pending for a subsequent run.
* accept: records a clean or accepted observation atomically with the feature
  rows and prints track-specific warning counts and original captured lines.
  Unclassified native stderr is also shown, but does not change policy.
  The JSON scan summary includes
  decoder_rejected and decoder_warned_accepted. Other failures remain failures.
* Standalone analyze-features emits a typed failure on rejection; rejected
  attempt persistence is currently scan-only. Accepted standalone JSON
  reports contain the captured arrays; non-JSON reports print the lines.
  A completed rejected worker with captured AudioLoader warnings retains the
  original lines even if its binary response failed. Other worker errors
  show available captured stderr when a complete capture exists, but do not
  persist a successful diagnostic observation. Timeout/transport or capture
  failures may prevent recovery of diagnostic text.

Both guarded policies have distinct versioned preprocessing identities (the
DSP mathematics has not changed). Historical records cannot count as guarded
or be skipped. Use a new output DB (e.g. essentia-guarded.db), keep the old DB
as an experimental snapshot. The additive feature_decode_diagnostics table
retains the latest observed result per exact track/model/fingerprint. The
additive feature_decode_messages table stores the original message arrays and
omitted counts under the same key, atomically with the observation. Older
count-only guarded rows without a message record are eligible for retry, not
fabricated empty captures. The tables are not an append-only audit history;
a successful retry replaces the previous observation for the same key.
These logs can contain local paths: keep the sidecar and console output private. Existing SQLite-v3 readers can read feature rows;
consumers must pin the intended guarded model fingerprint. Reopening with older
scanner source that refuses extra tables is not supported. No schema-version
bump, no automatic modification of original audio or Bliss DB. A reject
observation records queued stat rather than a verified post-analysis hash.

Example diagnostic query:
```sql
SELECT d.track_file, d.model_id, d.status, d.warning_count,
       m.warning_messages_json, m.other_stderr_messages_json,
       m.warning_messages_omitted, m.other_stderr_messages_omitted
FROM feature_decode_diagnostics d
LEFT JOIN feature_decode_messages m USING (track_file,model_id,model_key)
WHERE d.status <> 'clean' OR d.stderr_lines > 0
ORDER BY d.track_file, d.model_id;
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

On the subsequent analysis-provenance branch, [opt-in reanalysis](analysis-provenance-reanalysis.md) supersedes the older automatic retry semantics: unchanged rejected/failed observations are retained, explicit selections authorize retries, and successful historical vectors are not destroyed by a failed retry of unchanged source audio. The standalone parity and strict diagnostic contracts remain distinct.
