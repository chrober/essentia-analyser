# Improvement-specific selection and execution (v2)

The registry associates stable improvement IDs with observed diagnostic codes.

| Benefit ID | Diagnostic | Explicit processing mode | Availability |
| --- | --- | --- | --- |
| container-recovery-v1 | decoder.open_failed | --container-recovery | Experimental implementation |
| native-streaming-v1 | native.patch_limit_exceeded | --native-patch-streaming or --native-pcm-streaming | Experimental implementation |
| packet-recovery-v1 | decoder.invalid_packet | None | Planning only |

An available implementation is not proof of successful repair or permission to
reuse incompatible output. The original buffered patch limit is a single
benefit; both streaming protocols satisfy that benefit. An existing streaming
attempt is not retried just because the other streaming protocol is selected.

## Read-only retrospective report

    essentia-analyser improvement-report --db features.db --include-tracks

Contract v2 reports potential beneficiaries from the existing database without
audio/model access, migration or reanalysis. Counts are deduplicated per rule
and can overlap. Recovery cohorts require the latest observed failure for all
selected heads, known positive source size and nonnegative timestamp, exact
recognized error and no active feature for any head. A later partial-head
observation suppresses older full-cohort evidence. Prior completed attempts
of the same benefit at the same recorded stat are excluded, even if an
ordinary failure occurred later. Recipe IDs and known preprocessing markers
recognize both streaming protocols. The report remains a retrospective
upper-bound planning aid, not a live-file stat check or executable manifest.

The packet warning cohort requires current matching feature/diagnostic rows
for all requested heads, consistent hash and stat, and recognized invalid
packet warnings. This does not assert damage or promise improvement. No
packet recovery is implemented, so these rows are never executed by this mode.
Unclassified native transport/response errors are not guessed to be long
tracks or container problems.

## Explicit execution

Choose one experimental processing mode with its required native worker,
explicit decoder policy, models and source root. The following are additional
scan-features flags, not complete invocations:

    --reanalyse improved --native-pcm-streaming --dry-run

    --reanalyse improved --container-recovery --dry-run

Patch-streaming is an alternative to PCM streaming, not an additional benefit.
For container recovery the decoder policy must be accept. The old producing
failure must have the same known guarded decoder policy and recorded source
root/library mapping; legacy failures without this evidence remain report-only.
The normal scan catalogue, optional manifest, --only-track and --max-new
bound the selection. Missing or changed source files do not become selected
improvements merely because they appear in the report. The live source must
be a regular in-root file, and its size and timestamp must match the failed
observation. Source paths are checked without descendant symlink/reparse
traversal. An old failure does not have a verified SHA-256, so matching stat
is not proof of unchanged bytes. Any new successful analysis still passes the
normal before/after source SHA-256 guard. A source change should be handled
by a separate normal incremental scan.

Preview reports each selected key, pending count and improvement_reanalysis
summary (improvement_id, history_candidates, changed_source_skipped and
unchanged_stat_selected). Preview is read-only and never initializes ONNX.
History candidates are scoped to visited catalogue keys and the selected
improvement; candidates skipped for path errors are not live selections.
--max-new bounds pending attempts, not the retrospective whole-database count.
No ordinary new track or existing successful feature is selected in this
initial execution policy, including partially populated successful heads.

Remove --dry-run only after reviewing the cohort and validating the experimental
processing mode. If existing requested heads have other exact fingerprints,
--allow-profile-migration remains independently required for writable scans.
This may introduce mixed exact keys; do not publish them to exact-key-only
consumers. No semantic admission is implied. Reanalysis cannot be combined
with semantic admission, move reconciliation, missing cleanup or embedding
exports in this version. No migration of old feature keys or fabricated
provenance occurs.

The existing transaction for each completed attempt records the actual
producing run recipe, enabled improvement mode and explicit benefit ID,
diagnostics and outcomes. Once a completed retry was recorded at the same
source stat, a subsequent improved scan will not repeat the same benefit.
This includes failed native/ONNX attempts; a manual explicit failed retry may
be appropriate for transient failure after investigation. Missing or
unmappable paths are reported but do not consume the improvement attempt
or overwrite the original failure evidence. Cancelled unstarted jobs are not
recorded as completed attempts. Existing ordinary reanalysis modes are unchanged.

Use one writer and a stable root. No automatic reanalysis is enabled. Actual
native/ONNX verification and compatibility admission are independent milestones.
Fixture CI covers selection, aliases, prior attempts, stale source stat,
active rows, preview byte preservation and no-inference excluded cohorts.
