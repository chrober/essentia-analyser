# Semantic compatibility admission: reviewed directional decision v1

## Why this milestone exists

A mathematical result can be equivalent even when exact implementation
fingerprints differ. The exact model key still records what produced each
vector; the analysis recipe also records original inference label order,
effective threads, pipeline revision and enabled improvements. Neither a
similar semantic family nor a successful native DSP test proves that two
full ONNX pipelines are equivalent. Never rewrite a model key, fabricate a
producing attempt, or infer transitive compatibility.

The review milestone implements a private, versioned review artifact and verifier.
The scanner now has an explicit, opt-in runtime policy described below. Without
that policy the exact profile gate is unchanged. No actual compatibility review
for the library, release, or consumer activation is granted. No new native
worker binary is needed.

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

## Explicit scanner runtime policy (v1)

The review verifier can compile an independently trusted approved review into
a private runtime policy using its existing verify command plus:

    --policy-output new-runtime-policy.json

Both Genre87 and MoodTheme56 must be explicitly reviewed. The compiler
rechecks the actual cohort DBs, manifest, sources and review pin, writes a new
file exclusively, and prints its exact file SHA-256. Keep the approved review,
evidence inputs and policy digest in the authorized private workflow. A raw
review or compact verification stdout is not a scanner policy.

Use the actual reviewed target scanner and native worker with the exact
reviewed model files, decoder policy, threads and preprocessing flags. Append:

    --admission-policy new-runtime-policy.json --admission-policy-sha256 <trusted-policy-sha256> --dry-run

Remove --dry-run only after reviewing the counts and authorizing the mixed
exact-key library. The actual running scanner executable hash must match
the reviewed target, so a new runtime-capable build must be included in
the paired validation. A policy from the older validation executable
cannot be reused merely because its model keys match.

### Multiple independently reviewed source profiles

A single policy is still accepted. To use multiple direct approvals in the
same scan, package 2–16 individually compiled policy files:

    python scripts/review_profile_admission.py bundle --member A-to-target.json <trusted-A-pin> --member B-to-target.json <trusted-B-pin> --source-root cohort --output runtime-bundle.json

This command preserves the exact UTF-8 bytes and SHA-256 of every member.
It checks each independently supplied pin, requires one common exact target
identity and model metadata, and creates a new file exclusively. Different
target cohort DB digests are permitted. It is packaging, not evidence review:
keep every original review/evidence and independently trust each member
before authorizing the resulting bundle digest. The scanner revalidates the
outer pin and every member's own pin, schema, recipe, model fingerprints
and scopes. Nested bundles, duplicate source identities and mixed targets
are rejected. Bounds: 4 MiB per policy, 32 MiB for the bundle. Pass the bundle
file and its independently trusted digest using the same two scanner flags.

For the global database gate, the allowed exact model keys are the union
of the reviewed source keys and common target keys. For a particular track,
one complete policy must cover both heads and their single producing
attempt. Policies with identical model keys but different producing
executable/recipe identities may coexist; actual producing provenance
determines which is applicable. A mixed-head pair or scope assembled across
policies is never admitted. No reverse or transitive grant is inferred.
For duplicate source identities, create one explicitly reviewed policy
rather than unioning independent scopes. The summary includes the outer
policy/bundle digest and member_policy_sha256s.

This extension does not add container recovery to reviewable transitions:
the existing parity evidence contract excludes recovery diagnostics. A
recovered result requires a separate content-bound validation/review
extension before it can be admitted to a streaming target. No such
approval is inferred from this bundle capability.

The scanner requires schema v4, a source-root scan (filesystem or manifest),
and both exact requested heads. It rejects unrelated stored fingerprints,
mismatched stored model metadata, wrong target executable/recipe/native
deployment/platform, invalid policy schema, digest or scope. The policy
cannot be combined with explicit reanalysis, embeddings or Bliss-mapped keys.
The exact gate is unchanged without a policy.

### Combined filesystem maintenance

On an unrestricted filesystem scan, both maintenance flags can be combined
with an independently pinned policy or bundle:

    --reconcile-moved --remove-missing --admission-policy runtime-bundle.json --admission-policy-sha256 <trusted-pin> --dry-run

Discovery and the global profile gate run first. Move reconciliation uses
the existing one-to-one exact-byte match and original producing-attempt
chain. For an older-profile match, one complete direct policy must admit
both original heads, using their stored source stat and the independently
hashed destination bytes; a changed destination timestamp is allowed.
Later failed observations at either identity block admission. No producing
key, scores or original attempt is rewritten. The relocation chain records
the new identity and stat. Dry-run counts such moves as admitted without
writing the database; a writable scan rechecks admission at the new path.

An exact hash match that fails older-profile qualification retains the old
identity and withholds its destination from inference in that invocation.
The protected old identity is not deleted by the subsequent cleanup.
Ambiguous hash groups retain the existing reconciliation behavior. Confirmed
missing identities without a protected match may be removed by explicit
cleanup. The move report adds admitted_matches and withheld_admission_matches.
Protection is scoped to the current combined operation, not a durable
tombstone. Move and cleanup transactions remain separate. Use a stable
root and one writer; previews are not filesystem snapshots. Manifest,
exclusion, single-track and mapped-catalogue maintenance restrictions
remain unchanged. Explicit reanalysis stays separate.

For each track with a reviewed source key, both requested heads must
belong to the same successful producing attempt, with valid direct or
relocated identity chain, exact source recipe/build/model metadata, current
stat and complete matching guard diagnostics. Later failed observations,
unknown provenance, mixed or incomplete source heads, changed files, recovery
and unapproved scope are withheld. The scanner independently hashes eligible
current source bytes and rechecks their stat. It does not merely trust
stored timestamps or the review cohort digest. On success no inference,
vector rewrite, key alias or synthetic success attempt is performed.

The JSON summary adds semantic_admission with the policy SHA-256,
admitted_tracks and withheld_tracks. Admitted is a subset of up_to_date;
withheld is a subset of retained_unverified. Withheld tracks are not
scheduled for replacement, and a completed scan with withheld tracks has
a nonzero CLI exit and completed_with_errors terminal. Normal target-key
incremental behavior and new-track analysis continue. A writable run
records the policy digest in run settings; no actual producing attempt
is modified. Dry-run is read-only. Source hashing can incur significant
NAS I/O; no claim of an atomic filesystem snapshot or whole-library
verification in a bounded scan. Use one writer and stable source root.

Similarity and Guidance readers must support this same directional
contract before publishing mixed-profile generations. They are intentionally
not changed here. [Improvement-specific reanalysis](improvement-selection.md) is a separate explicit selection and execution policy; it cannot yet be combined with runtime admission. There is still no actual approved policy
for the existing private library.

CI tests use synthetic SQLite cohorts and small byte fixtures, including
positive explicit per-head review, pending/rejected decisions, re-pinned
tampering, wrong trust pin, same-size audio mutation, reverse transition,
score drift, unknown preprocessing, all-warned evidence, and read-only
input equality. Fixture tests verify the contract, not actual audio parity.


## Historical guarded-buffered recipe evidence (explicit opt-in)

Older scanner builds recorded `model_profiles` (including actual classifier
label order), exact keys, native hashes, threads, guarded preprocessing and
platform before the `analysis_recipe` digest was introduced. A closed,
independently pinned library can be inspected with:

    python scripts/prepare_historical_recipe_evidence.py --db <closed-library> --expected-db-sha256 <pin> --scanner <original-executable> --expected-executable-sha256 <pin> --source-commit <reviewed-source-revision> --output <new-private-file>

This produces unsigned historical evidence containing the source revision
assertion, library and executable hashes, and exact UTF-8 SHA-256 digests of
the original recorded settings strings for up to 64 producing run settings.
It verifies the historical buffered contract against the stored model
identities; one reconstructed recipe is required. No historical run, feature,
or source file is modified. The source revision assertion does **not** prove
that a particular executable was built from that revision; the reviewer must
independently establish that association and review the implementation
semantics (guarded buffered EffNet, per-patch sigmoid mean, no improvements).
No approval is implied by preparation.

For a bounded historical cohort preserving the exact original run settings,
supply `--historical-baseline <file> --historical-baseline-sha256 <trusted-pin>`
to the parity comparator and to both review prepare and verify. The
comparator reconstructs the recipe from original recorded label order and
settings, not from sorted labels or current defaults. Only absent recipes,
never malformed or contradictory contemporaneous recipes, are supported.
The complete historical evidence is included in the review binding and
compiled directional source side. A normal target must have a contemporaneous
recipe. Runtime checks require the exact original executable, original
settings digest, exact profile metadata and label order in addition to
all existing per-track provenance, byte-hash and scope checks. No unlinked
features can be admitted this way. Existing v1 nonhistorical policies
retain their original behavior. A later source or settings change requires
new evidence and review; no automatic extrapolation or retroactive database
backfill. Cohort construction, independent parity and explicit review are
still required before a historical policy can be used.

## Structured withholding diagnostics

The scan summary's `semantic_admission.withheld_reasons` object maps stable
snake_case reason identifiers to track counts. It is empty when nothing is
withheld. Its counts sum to `withheld_tracks`; they are not per-model counts.
Detailed progress reports `WITHHELD UNVERIFIED [reason] path` instead of
`WITHHELD INCOMPATIBLE path`. Consumers of the human-readable legacy prefix
must update their parsers; prefer the JSON counters.

Reasons describe a blocking check, not demonstrated numerical incompatibility.
The scanner stops at the first blocker within each policy, and does not
enumerate every potential problem. Missing or inconsistent producing records
can prevent later checks. If different applicable bundle members report
different blockers and none admits the track, the track is counted once as
`multiple_policy_blockers`. Relocation withholding is counted once as
`unverified_relocation`.

Reason identifiers:

- `incomplete_heads`, `missing_producing_attempt_link`,
  `unverified_producing_evidence`, `missing_or_inconsistent_records`
- `source_stat_mismatch`, `source_hash_mismatch`
- `producing_run_mismatch`, `invalid_feature_values`,
  `different_producing_attempts`, `later_failed_observation`,
  `head_evidence_mismatch`
- `invalid_decoder_diagnostics`, `unobserved_content`,
  `decoder_warning_outside_scope`, `other_stderr_outside_scope`,
  `patch_limit_outside_scope`
- `no_matching_policy`, `multiple_policy_blockers`, `unverified_relocation`

Source I/O failures, unstable source guards, SQL errors and global policy
validation failures remain errors rather than successful per-track
withholding decisions. Existing policy membership, original model keys,
inference scheduling and fail-closed behavior are unchanged. No schema or
policy-format change, new persistent hash cache, or authorization of
additional feature reuse is introduced. As with other executable changes,
an existing policy pinned to a different scanner binary cannot authorize
this new binary without separately verified target evidence.

## Admission performance measurements

A scan with an explicit admission policy includes
`semantic_admission.performance` in its JSON summary. The instrumentation
is enabled automatically for that policy path, including read-only previews
and scans with one or several analysis workers. It does not initialize
inference, change admission conditions, or change verification concurrency.

| Field | Measurement |
| --- | --- |
| `initial_validation_seconds` | Scan initialization through the first read-only profile/database gate, including model/profile and policy verification. |
| `source_selection_seconds` | Track selection, including filesystem discovery or manifest validation as appropriate. |
| `setup_and_maintenance_seconds` | Database setup, additional writable-run gate/history where applicable, and optional catalogue reconciliation/cleanup. |
| `path_resolution_seconds` | Cumulative initial per-track source mapping/path validation. |
| `source_stat_seconds` | Cumulative per-track initial stat conversion or separate file-stat calls, including unavailable sources. When leaf metadata is reused, the I/O is attributed to path resolution. |
| `admission_path_validation_seconds` | Cumulative additional admission-path safety validation. |
| `evaluated_tracks` | Completed direct per-track admission evaluations, including NotApplicable and withheld outcomes. |
| `stored_evidence_seconds` | Cumulative evaluation duration minus source-verification callbacks; includes SQLite, feature/JSON checks, and policy matching, not pure SQLite query time. |
| `source_verification_seconds` | Cumulative full source-verification callback time. |
| `source_read_seconds` | Time inside file reads (including EOF reads). |
| `source_sha256_seconds` | Time updating the SHA-256 digest and finalizing/formatting it. |
| `source_guard_overhead_seconds` | Remaining source-verification time, including open, path/stat stability checks, comparison and instrumentation overhead. |
| `source_hash_checks` | Number of completed full-file hash checks, including failed hash comparisons and repeat reads for distinct applicable policies. |
| `source_bytes_read` | Sum of actual bytes returned by file reads within those completed full-file checks. |

Read time, SHA-256 time and guard overhead partition source-verification time
(up to timer precision). Do not add them again to the source-verification
total. Durations are elapsed coordinator time, not exclusive CPU time.
During productive parallel analysis they may overlap the work of analysis
workers. The metrics do not account for every scan phase or guarantee that
their sums equal total elapsed scan time. Fatal errors continue to use
existing error handling rather than yielding successful scan summaries.

Logical read bytes are not measured network traffic or physical storage
bytes: the operating system may cache reads. Hash-read details cover direct
admission verification, not separate relocation pre-hashing, model/executable
checks or inference reads. Relocation and cleanup are included only in the
setup/maintenance duration, and their existing reports are unchanged.
`source_hash_checks` is not a unique track count for multi-policy bundles.
Ordinary analysis source guards do not use per-read timing.

Use a bounded, reproducible representative cohort and a fixed database
snapshot to characterize the bottleneck before selecting a concurrency
strategy. Compare logical bytes per verification second, read/CPU/guard
fractions and whole-scan throughput. Record storage/cache conditions and
process priority for comparisons. Do not equate read time with physical
NAS latency or use these measurements to waive content checks. This change
does not authorize a new target binary or introduce a persistent proof cache.

### Initial source-stat reuse and detailed filesystem costs

Ordinary filesystem-selected tracks (including admission scans) reuse the
fresh leaf metadata from component-wise path validation to obtain file size
and modification time. This saves one explicit `metadata(path)` call per
track on that path. No directory or file metadata is cached between tracks.
Manifest/Bliss mapping and improvement-specific retry keep a separate stat.
The initial snapshot is taken at the leaf check, immediately before
conversion, rather than at a second following stat. It is not a guarantee
of source stability. As before, normal incremental stat-based reuse is not
a full byte identity check. Source guards, additional admission path
validation and pre/post-hash checks are not removed or weakened by a cache.
Concurrent filesystem changes can race with the initial snapshot, as with
the earlier separate stat; this is not an atomic filesystem snapshot.

Additional admission performance fields:
- `initial_stat_calls`, `initial_stat_reused`: counts of separate initial
  stat attempts and fresh leaf metadata conversions.
- `initial_path_component_checks`, `admission_path_component_checks`: counts
  of explicit component metadata checks in completed ordinary filesystem
  initial validations and completed additional admission path validations,
  respectively. Their durations are included in the existing corresponding
  path timing fields. Failed path walks and manifest/discovery operations
  are not included in these counts.
- `source_guard_operations`: nested `open`, `handle_metadata`,
  `path_metadata`, `canonicalize` counters, each with `calls` and
  `seconds`. These cover completed direct admission verification callbacks,
  not relocation or ordinary analysis. One successful matching hash
  verification normally calls open once, handle metadata twice, path
  metadata twice, and canonicalize three times. Mismatching hashes do not
  perform the final successful-match recheck.

The guard operation durations are a subset of source_guard_overhead_seconds
and must not be added again. Counts are application-level API calls, not
physical disk or network requests. There is no measured wall-time speedup
yet. Do not remove independent admission path checks, post-read guard
checks, or canonicalization on the assumption they are redundant; evaluate
their costs and safety separately, including concurrent path replacement,
symlinks/reparse points, and supported filesystems. No persistent cache,
additional worker pool, policy or schema change is introduced.

### Diagnostic comparison of adjacent direct-source guard checkpoints

Direct admission currently hashes the original file, checks the open handle
and resolved path, compares the digest, and (on a match) immediately
checks the path again. No decoding or deferred writer work occurs between
these adjacent post-read path observations. The analysis and relocation
paths do have independent consumers, so their later checks must remain.

The experimental coalesced candidate computes and compares the full digest
while the original handle remains open, then performs one final handle and
path stability checkpoint, also on a mismatching digest. It eliminates one
path metadata call and one canonicalization per matching direct verification.
This is a candidate with fewer independent observations, not proof of
equivalence for every concurrent filesystem race. Neither version provides
an atomic snapshot, and Windows handle identity is not strengthened here.
The productive admission path still uses the baseline, including its
separate recheck.

Use the explicit diagnostic command to measure both variants in release
builds without a model registry, worker, SQLite database, or runtime
admission policy:

```text
essentia-analyser probe-source-guard --source-root <root> --manifest <json> --variant baseline
essentia-analyser probe-source-guard --source-root <root> --manifest <json> --variant coalesced
```

On Windows add `--priority above-normal` for the same priority in both
runs. The JSON manifest contains `tracks`, an array of objects with
`track` (portable root-relative key), `file_size` (bytes),
`modified_ns` (Unix epoch nanoseconds) and `sha256` (expected lowercase
hexadecimal SHA-256). Use previously captured trusted source identities,
not freshly generated hashes as substitutes for historical proof.
The probe accepts at most 256 tracks, at most 64 MiB expected size each,
at most 4 GiB total expected size, and a 1 MiB manifest. These are planned
byte limits, not a hard read quota for concurrently growing files.
It checks each path and expected stat before reading, aborts on I/O or
stability errors, and reports mismatching content with a nonzero exit.
It emits aggregate operation counts/times and no successful track list.
It does not grant admission, initialize ONNX, recursively discover files,
or write any audio/database state.

Expected operation counts for one matching stable file, excluding the
common initial path-component walk:

| Operation | Baseline | Coalesced candidate |
| --- | ---: | ---: |
| Open | 1 | 1 |
| Handle metadata | 2 | 2 |
| Path metadata | 2 | 1 |
| Canonicalize | 3 | 2 |

For benchmarking use comparable disjoint size/locality cohorts with reversed
variant order, or paired runs with explicitly reported cache bias. Do not
claim a measured speedup from operation counts alone. Test normal and
changed files, stale stats and path replacement. Production activation
requires measurement and review of race semantics; no schema or policy
change, new persistent cache or concurrency change is introduced.

### Windows handle-identity diagnostic

The existing Windows FileStamp contains size and modification time, not
a filesystem object ID. Replacing a file after hashing at the same path
with the same size and timestamp can therefore evade stat/path comparison.
Unix FileStamp already includes device and inode. Neither implementation
detects every in-place same-stat mutation after reading.

The Windows-only diagnostic candidate
`probe-source-guard --variant handle-identity` keeps the hashed file open,
then reopens the current path with FILE_READ_ATTRIBUTES, normal shared
read/write/delete access and FILE_FLAG_OPEN_REPARSE_POINT. It checks both
handles' regular-file status, reparse attributes and expected stat. It
compares their FILE_ID_INFO (volume serial plus 128-bit file ID) while
both handles remain open, and obtains the normalized DOS path from the
reopened handle via GetFinalPathNameByHandleW. That path must equal the
existing pre-read canonical path. The current path metadata and final
resolved name are obtained from the same reopened object rather than
separate path queries. The digest is still computed over all original
file bytes. The initial component walk is unchanged.

This is strictly a diagnostic variant, not a runtime admission mode.
The baseline and coalesced variants remain available; analysis,
relocation and productive admission are unchanged. No filesystem ID is
persisted or shared across tracks. Unsupported FileIdInfo, unusable
zero IDs, reparse attributes, normalized-path errors or disagreements
fail the diagnostic. There is no silent fallback to matching by size/time
alone. A future productive optimization would need a deliberately
reviewed conservative fallback or withholding policy.

Expected logical operation counts for one matching stable Windows file:

| Operation | Baseline | Coalesced | Handle identity |
| --- | ---: | ---: | ---: |
| Read open | 1 | 1 | 1 |
| Metadata-only identity open | 0 | 0 | 1 |
| Handle metadata | 2 | 2 | 3 |
| Path metadata | 2 | 1 | 0 |
| Path canonicalize | 3 | 2 | 1 |
| File identity queries | 0 | 0 | 2 |
| Handle final path | 0 | 0 | 1 |

The last three new Windows-only counter fields are additive in the
operation report. A handle final path counter measures one logical helper
invocation (buffer resizing may require more than one Win32 call).
The extra identity calls mean the candidate is not guaranteed to be
faster than coalesced or baseline. SMB implementations and filesystem
support differ; normalized handle-path lookup can still query ancestor
names. Windows file IDs are compared only within this short-lived
two-handle checkpoint, never assumed durable over reconnects/restarts.
A path or ancestor can still change after the final check. This does
not implement a handle-relative ancestor traversal, snapshot, locking
scheme or symlink-race proof; keep the existing path walk and do not cache
its results across files.

The Windows regression fixture deliberately renames the original file
while its handle is alive, replaces it with different bytes at the
same path, restores the exact timestamp and verifies the identical stat
before requiring an identity rejection. Additional stable and
mismatching-digest controls exercise the diagnostic and its counters.
Local Windows CI tests are not evidence of support on a particular NAS.

Microsoft API references:
- [FILE_ID_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info)
- [GetFileInformationByHandleEx](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getfileinformationbyhandleex)
- [GetFinalPathNameByHandleW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfinalpathnamebyhandlew)
- [CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)

Do not activate solely from stable-file performance results. Review
concurrent-change cases, Windows/NAS capability and measured end-to-end
costs before selecting a production checkpoint. No additional parallelism,
policy/schema changes or generalization approvals are introduced.

### Explicit legacy Windows identity diagnostic

Some network filesystems reject FileIdInfo even though the older
GetFileInformationByHandle API can provide consistent file indexes.
The Windows-only `probe-source-guard --variant legacy-identity` selects
that older API explicitly. It compares the volume serial number and
combined high/low 64-bit file index of the two simultaneously open
handles. The same stat, reparse and normalized-final-path checks,
full-file hash comparison and operation accounting as the 128-bit
handle-identity variant are retained. The API's additional directory
and reparse attributes are checked, and a zero file index is rejected.
An unsupported or failed query is an error; no implicit downgrade
from the 128-bit API is performed. As with the existing diagnostic,
the identity query occurs at the post-read checkpoint, not a preflight.
Use a small metadata-only capability test before a larger comparison.

A consistent sample is not a guarantee of filesystem-wide uniqueness.
Microsoft notes that 64-bit indexes are not necessarily unique on ReFS
and network servers can return partial information. A future automatic
selection policy would require provider-specific evidence, must prefer
128-bit IDs where usable, and must never retry an identity mismatch,
access failure or unexpected I/O error with a weaker API. Do not mix
the ID namespaces or persist them across sessions.

The legacy variant adds no calls relative to the 128-bit diagnostic.
It is not enabled in admission, analysis or relocation. Tests on
Windows cover matching and mismatching digests, operation accounting,
and replacement with different bytes at identical size and timestamp
while the original handle remains open. CI fixtures are local; a
read-only NAS capability test does not establish replacement safety
on the NAS. No performance gain or production fallback is claimed.

References: [BY_HANDLE_FILE_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/ns-fileapi-by_handle_file_information)
and [GetFileInformationByHandle](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandle).
