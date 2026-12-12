# Read-only diagnostic inventory and taxonomy v1

The diagnostic report is a non-destructive first step towards explicit
improvement-specific reanalysis. It can classify raw evidence already stored
by the decoder guard and analysis-provenance branches, including the ongoing
full-library scan with PR #9. No audio files, models, ONNX sessions, native
workers, migration or reanalysis are needed. It reads a consistent SQLite
snapshot; use a stopped scanner or a separate SQLite backup to avoid
contending with an active writer.

```powershell
essentia-analyser diagnostic-report --db features.db --json
essentia-analyser diagnostic-report --db features.db --include-tracks --json
```

The stable, versioned taxonomy derives codes from exact known messages,
explicit outcome fields and captured decoder diagnostics. Examples:

- decoder.invalid_packet: the exact AudioLoader invalid-data send-packet
  warning, including the recognized Essentia logger prefix.
- decoder.send_packet_error, decoder.receive_frame_error,
  decoder.read_frame_error: matching known message prefixes.
- decoder.open_failed: a native AudioLoader open failure within the known
  C++ error envelope.
- native.patch_limit_exceeded: exact known native IPC cap message.
- native.response_failed / native.deadline_or_transport_failure:
  incomplete evidence, do not claim a specific underlying cause.
- source.unavailable, source.mapping_failed, storage.failed:
  explicit stored outcome.
- decoder.warnings_rejected: typed rejection evidence from existing
  diagnostics_json or legacy rejected observations.
- diagnostic.observation_unknown, diagnostic.message_capture_unknown,
  decoder.warning_not_captured, diagnostic.capture_inconsistent:
  incomplete or inconsistent evidence, never assumed clean.
- decoder.warning_unclassified / analysis.failure_unclassified:
  unknown case, retain original messages in the source database.

The report separates current feature-head observations, historical failed
attempts, and legacy strict rejections without current features. A current
observation must match the feature's exact model key, source SHA-256 and
source stat (when stored). Distinct track counts deduplicate Genre/Mood
heads. Observations count heads or completed attempts, NOT occurrences of
warning messages. A track can have several codes. Legacy rejections can
overlap recorded attempt history; never add those counts as a total.
An unknown diagnostic for one head does not establish that the other is
unknown, so warned and unknown track totals may overlap.

This inventory does not declare any stored feature valid/invalid for
similarity, assess damage severity, identify a pristine reference, or decide
that a historical failure is still retryable. It does not interpret opaque
failure text as a precise cause if the known envelope is absent. Legacy
errors that existed only in console logs are unavailable to this report.
The absence of history is explicitly indicated. Current successful
observations with zero captured warnings are not evidence that the file
format is perfect.

No schema change is needed: original diagnostics are the source of truth
and these codes are derived deterministically at query time. Taxonomy
version 1 is the interpretation contract. Future typed diagnostic capture
can extend this inventory and retain the original text. Improvement-specific
reanalysis will need versioned rules, exact current-source/profile checks,
and explicit user selection. This report never authorizes or schedules
reanalysis. Do not use the historical failure list as an automatic retry
manifest.
