# Semantic compatibility admission: reviewed directional decision v1

## Why this milestone exists

A mathematical result can be equivalent even when exact implementation
fingerprints differ. The exact model key still records what produced each
vector; the analysis recipe also records original inference label order,
effective threads, pipeline revision and enabled improvements. Neither a
similar semantic family nor a successful native DSP test proves that two
full ONNX pipelines are equivalent. Never rewrite a model key, fabricate a
producing attempt, or infer transitive compatibility.

This milestone implements a private, versioned review artifact and verifier.
It is **not** a scanner profile-gate bypass, database migration, release,
consumer activation, or a decision about any actual library. The current
scanner, similarity engine and Guidance provider must still enforce exact
profile identities. No new native binary is needed.

## Evidence and bounds

The tool uses the existing paired parity verifier on two independently
closed v3/v4 cohort databases and the independent planned track manifest.
Both must have complete Genre87 and MoodTheme56 features with a direct
successful producing attempt, intact source stat/hash, exact score bytes,
patch count, complete guarded decoder diagnostics, and one homogeneous
producing recipe/build/platform per side. Both heads must match exactly;
a reviewer can choose a narrower per-head scope but cannot approve drift.

The original aggregate evidence format remains unchanged. The review
binding additionally includes a private set of observed content tuples:
original audio SHA-256, file size, patches, canonical diagnostic digest,
diagnostic class. It independently reads and hashes every cohort source
file, checks size against stored evidence, verifies stable stat before,
during and after reads, rechecks paths and stat at the end, and verifies
the paired DB and manifest digests again. It does not claim an atomic
filesystem snapshot. A copied, byte-identical cohort may have different
current timestamps; original producing source stats must still agree
between the paired DBs. Require a stable isolated cohort, not the live
library root. No audio decoding/inference is performed by this tool.

Limits: 512 tracks, 256 MiB per sidecar, 4 MiB manifest/review, 16 GiB total
source audio. Sources must be regular in-root files, with no descendant
symlink/reparse traversal. All reviewed files remain private. Aggregate
parity evidence does not expose track paths or hashes; review files contain
audio hashes and exact provenance, so do not publish them.

## Reviewable transitions

V1 deliberately supports only explicit guarded original Essentia C++
buffered, patch-stream and PCM-stream recipes, with known worker binary
AND deployment hashes. Same-mode exact-build changes and forward
buffered -> patch/PCM or patch -> PCM transitions may be reviewed.
Both sides must have identical model content, classification label
meaning/order, aggregation, validation marker, threads, guard policy,
platform and paired results. Unknown recipes, recovery, reverse streaming
transitions and missing provenance fail closed. No scope for transcoding,
different audio, modified model weights, newly supported inputs or
unobserved diagnostic classes is automatically granted.

The direction is **baseline-to-candidate**. An approved relationship from A
to B neither establishes B to A nor A to C. A new review is needed for a
different pair or scope. The decision binds both actual executable hashes,
exact head keys, recipes and native deployment identities from evidence.
Do not assume that a subsequent executable build or a different original
producing recipe is covered merely because the model key is unchanged.

## Procedure

Use the actual closed parity cohort DBs and manifest generated during local
validation. File names here are illustrative; keep the pending review
outside the audio directory.

    python scripts/review_profile_admission.py prepare --baseline old.db --candidate new.db --manifest tracks.txt --source-root cohort --output pending-review.json

The new UTF-8 file is created exclusively, never overwritten. Preparation
requires EXACT_ON_COHORT and all checks above. It sets decision=pending,
empty reviewer/rationale/limitations and a null scope for each head.
No approval is inferred from exact parity, build success, or file creation.

An authorized reviewer inspects the binding and independent build/DSP/ONNX
validation reports, identifies limitations and explicitly decides what to
approve. Change decision to approved only if justified; fill reviewer,
rationale, limitations and the chosen scope_by_head entries. Each selected
entry contains kind and rationale; leave non-selected heads null. Never
edit binding. Example shape for a selected head (not an actual approval):

    {"kind":"observed-content-only","rationale":"Specific reviewed justification"}

Two scope kinds:

- observed-content-only: require an exact content tuple from the evidence.
  Known warned/long inputs can be included only if the exact paired results
  and full diagnostics for that tuple were observed. Does not generalize
  beyond the observed tuple.
- ordinary-clean-2048: explicit reviewed extrapolation to unchanged audio
  producing at most 2048 patches with zero warnings AND zero stderr lines,
  complete guard diagnostics, no recovery, and exact bound producing and
  target recipe/build/platform. Requires at least one independently
  rehashed ordinary clean content example. That minimum is only a
  structural condition, NOT evidence of representative coverage. A reviewer
  must justify representativeness (formats, durations, source characteristics,
  native DSP validation, independent ONNX and diagnostic evidence) and
  explicitly acknowledge uncertainty. A tiny synthetic cohort must not
  be treated as library-wide validation.

Both scopes require current source-byte verification, valid producing
provenance and exact head identity. They never alter vectors or keys.
A missing/changed source, failed attempt, unknown diagnostics, recovery
or wrong recipe is not admitted. Future enforcement must implement these
constraints; this tool does not evaluate arbitrary library rows.

After reviewing the exact approved file, record its SHA-256 through a
trusted channel or locally controlled approval process. On Windows,
`(Get-FileHash -Algorithm SHA256 approved-review.json).Hash.ToLowerInvariant()`
computes the pin for an already reviewed file. Do not compute a pin from
untrusted input and call that authorization. The reviewer field is an
assertion, not authenticated identity or a digital signature.

    python scripts/review_profile_admission.py verify --baseline old.db --candidate new.db --manifest tracks.txt --source-root cohort --review approved-review.json --expected-review-sha256 <trusted-lowercase-sha256>

Verification requires the exact pinned file, recognized fields and version,
explicit approval, rationale, limitations, and at least one selected
distinct head pair. It recomputes the entire immutable evidence binding
from the actual inputs, including independent source hashes and scope
constraints. Pending/rejected reviews, tampered bindings, duplicate JSON
fields, unknown scope or version, and changed evidence fail nonzero. The
result REVIEWED_DECISION_VERIFIED is a structural and evidentiary review
verification, **not** proof of reviewer identity or universal equivalence.
The result explicitly has admission_granted=false and
runtime_activation=false. Keep the approved review and its evidence inputs;
do not treat the compact stdout verification result as an authorization
artifact by itself.

## Current library and next milestone

No actual reviewed admission has been issued. The pinned combined private
validation package has not yet returned its native/ONNX results. It
compares old and improved modes and includes separate legacy-baseline
comparison and recovery tests. An exact PCM-vs-patch cohort does not by
itself bind the original full-library buffered recipe/executable.
The existing database may contain earlier producing attempts without
complete version-1 recipe or deployment provenance. Inspect that evidence
before any admission, do not invent/backfill unknown provenance.
A narrower or additional paired validation may be required.

Next, implement a shared enforceable source/target admission policy using
a trusted reviewed decision, with actual producing attempts, source guard,
scope evaluation and explicit opt-in. The scanner must not infer a grant
from the aggregate report or from same-family fingerprints. Similarity and
Guidance readers must support the same exact directional contract before
publishing mixed-profile generations. Do not integrate into unrelated
Lyrion host infrastructure here. Improvement-specific reanalysis remains
an independent selection and execution policy.

CI tests use synthetic SQLite cohorts and small byte fixtures, including
positive explicit per-head review, pending/rejected decisions, re-pinned
tampering, wrong trust pin, same-size audio mutation, reverse transition,
score drift, unknown preprocessing, all-warned evidence, and read-only
input equality. Fixture tests verify the contract, not actual audio parity.
