# Improvement-specific selection: read-only planning v1

The registry contains stable improvement IDs container-recovery-v1,
native-streaming-v1 and packet-recovery-v1. They map to exact observed
diagnostic codes decoder.open_failed, native.patch_limit_exceeded and
decoder.invalid_packet respectively. These improvements are NOT implemented;
all rule availability flags are false. No execution option is added yet.

    essentia-analyser improvement-report --db features.db --include-tracks

This reports potential beneficiaries from the existing database without
audio/model access, migration or reanalysis. It does not imply actual source
freshness or compatibility with a future recipe. Counts are deduplicated
per rule and can overlap. Use a stopped scanner or consistent backup.

Recovery rules require the latest observed failure for all selected heads,
known source stat, exact recognized failure evidence, and no active feature
for any selected head. A newer partial-head observation suppresses an older
full-cohort failure conservatively. Already-applied IDs recorded in the
latest failed run recipe are excluded. Historical failures without durable
records cannot be recovered from this report. Opaque native failures are not
guessed to be patch-limit or container errors.

Warning rule requires current feature rows and matching guarded diagnostics
and message capture across every requested head, consistent original hash
and stat, and at least one recognized invalid-packet warning. It does not
assert that the audio is damaged or that a repair will improve features.
This is retrospective planning only, not a live-file stat check.

Future execution must be an explicit opt-in with installed rule capability
and version, exact source and recipe admission, current feature compatibility
checks, and transactional per-attempt applied-improvement recording. Failed
retries must not endlessly repeat, and existing usable features must remain
unless source identity has changed. A rule cannot authorize profile migration.
Do not pass this report directly as a scan manifest. No automatic reanalysis
flag is introduced; --reanalyse improved remains reserved for real fixes.
