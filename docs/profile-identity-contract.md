# Analysis identity contract v1

The exact model_key (unchanged in schema v4) remains the storage/reader compatibility gate. This
milestone does not change a single key, model row, feature vector or schema.
An analyser-only change (progress, diagnostics, scheduling) already preserves
the key when the actual native worker, deployment and preprocessing remain
unchanged. New run settings record three distinct identities:

- Exact stored model key: current SHA-256 contract, including native worker
  and deployment hash, model content hashes, preprocessing, aggregation,
  sorted labels and validation state.
- Semantic family candidate: versioned digest of the same fields excluding
  ONLY the two known native build/deployment hashes. This is a necessary
  family match, NOT sufficient evidence of numerical equivalence. Retain
  decoder policy markers, all model content hashes, aggregation and labels.
- Analysis recipe: versioned hash of exact head keys, effective inference
  threads, original output label order, pipeline revision and enabled
  improvements. Execution settings (workers, priority, console mode, paths)
  remain separate run metadata. Executable checksum and version remain
  separate build provenance. Actual runtime/decode duration, fallback and
  library versions still need additional telemetry. Historical label order
  cannot be reconstructed from sorted stored labels; do not backfill recipes.

`profile-report --db features.db` plus the intended --models-dir, --registry,
--models, --audio-backend, --essentia-worker and --decoder-warning-policy
arguments prints JSON. It hashes the selected model/native files, reads
stored metadata, and does not open audio, start inference or write SQLite.
Relationships are exact_match, same_family_unreviewed, different_family or
invalid_stored_identity. An unreviewed same-family result is NOT permission
to mix profiles. The ordinary scan gate and explicit migration consent
remain unchanged. No runtime cross-build equivalence is declared yet. The [review contract](semantic-compatibility-admission.md) is available for explicit evidence-backed decisions.

Future compatible worker updates require reviewed evidence for exact old/new
keys and recipe revisions, representative ordinary/warned/recovered audio,
long tracks, label mapping, patches and vector tolerance, per-head scope,
and consumer support for admitted multiple exact keys or explicitly
versioned canonical identity. Do not silently relabel old native hashes,
do not use transitive unreviewed aliases, and do not weaken existing
similarity/provider readers. Keep exact identities and actual producing
recipe for every new result. Changes in feature mathematics, model weights,
label meaning or unknown preprocessing remain incompatible until reviewed.

No full-library reanalysis is triggered. A report is advisory only.
