# Analysis provenance and opt-in reanalysis (initial implementation)

## Required policy

Maximize usable music similarity coverage. Preserve source files, valid features
and original diagnostics. A software upgrade, model/decoder improvement or
new diagnostic field must not by itself start a reanalysis. Normal scans
analyse new or source-changed tracks and missing requested heads; unchanged
failed attempts with recorded source state are retained. Unknown legacy
provenance is not a clean decode. Unavailable sources without a stat can be
checked again because their source state is unknown.

The existing model_key remains exact (including native binary and guarded
policy). Do not loosen similarity consumers' fingerprint checks. The first
implementation conservatively stops an ordinary scan before resolving NAS
paths if any existing requested head has a different fingerprint. Existing
features stay untouched. To analyse new tracks with a different profile,
use a separate DB, or explicitly authorize migration with both a reanalysis
selection and --allow-profile-migration. Preview does not require the migration
flag. Partial explicit migration can produce mixed fingerprints; consumers
must pin the intended key and not claim full coverage. Coherent-generation switching and semantic
compatibility declarations need a separate design with feature consumers.

## CLI (scan-features only)

No flag: ordinary incremental scan, no profile-only rebuild.

- --reanalyse warned: only tracks with a warning attached to their current
  successful vector, on the selected heads.
- --reanalyse failed: latest failed attempt covering the requested heads;
  legacy rejected records without a stored result are also candidates.
- --reanalyse incompatible: only existing requested heads with a different
  fingerprint (the selected track's requested heads are regenerated together).
- --reanalyse improved: explicit diagnostic-driven retry for the selected available processing improvement; see [improvement-specific selection](improvement-selection.md).
- --reanalyse all: all selected tracks, including new ones.

--dry-run performs read-only selection/stat checks, not ONNX or native decoding.
--max-new bounds attempted songs; --only-track or explicit manifest narrows scope.
These are explicit one-run selections, not persistent opt-in. Repeat warned/all
can select already processed tracks again; use manifest batches for resumability.
Incompatible selection naturally shrinks as migration succeeds.
The embedding export path remains an explicit request for missing cached embeddings.

## Analysis history (introduced in SQLite v3)

analysis_runs holds analyser package version, executable SHA-256 if obtainable,
effective preprocessing identity, native worker/deployment checksums, requested
priority, worker/thread settings, timeout, limits, OS/architecture and exact
requested model fingerprints. Existing feature_models retains full model
identities. Unknown source commit/runtime library versions are not fabricated.

analysis_attempts appends outcomes with source stat when known, verified source
SHA-256 and patch count for successes, captured decoder diagnostics (including
original warning text), and full error chains for failures. No attempt is
recorded on a read-only preview. Completed feature vectors, their producing
attempt and links are committed in the same SQLite transaction. Existing
legacy vectors are not backfilled with invented attempts. Standalone feature
writes clear stale producing-attempt links. Failed scan retries preserve previous successful vectors and their matching
diagnostics when source state is unchanged or unknown. When a completed attempt
establishes a different source hash (success) or observes a changed source stat
(failure), prior source-specific rows are archived in feature_retired_tracks,
including their original vector, diagnostic capture and producing attempt link
if known. They are removed from the current feature_tracks view atomically;
this also prevents unrequested heads for the old source from staying active
after a successful changed-source scan. Stat changes are conservative evidence,
not proof of modified audio samples. Unavailable sources without a new stat,
or changed bytes not detectable from the observed stat, cannot be certified
current. Consumers must still check source identity and fingerprint. The older strict rejection table remains
available for rejected tracks without prior results. Native protocol/transport
failures may not supply structured stderr; error chains are recorded as available.
History records completed observations, not interrupted in-flight jobs.
Do not run concurrent writers on the same scan database.

No changes to models, DSP, decoder behavior or native worker in this milestone.
Keep using explicit --decoder-warning-policy accept for tolerant diagnostic scans.
No automatic reanalysis flag is enabled by default. Improvement-specific selection is now explicit, and the [semantic compatibility admission contract](semantic-compatibility-admission.md) remains separate. Later: decoded sample/duration and fallback telemetry, run completion state, generation migration and consumer integration.
Long-track and unusual-container work and exact native parity remain separate.
The current writer uses schema v4. See [explicit migration and pre-release compatibility policy](schema-v4-consolidation.md). Backup before migrating an existing v3 sidecar.

Additional observations: successful attempts include analysis sample rate and
reported timings; run metadata includes actual model label order, model hashes,
aggregation, source selection and configured decoder policy. Local paths are
private. The summary distinguishes retained_failed from retained_unverified
(unknown source state or missing historical diagnostic capture); neither means
a verified current result. Existing strict rejection records at the same stat
are retained rather than retried without opt-in. Explicit dry-run prints exact
selected track keys and selection reason; no audio decoding or new attempt rows.
