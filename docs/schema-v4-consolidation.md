# Pre-release compatibility and feature database schema v4

## Development policy (2026-12-12)

No scanner binaries have been released to end users. Intermediate executable
versions, CLI shapes, schema layouts and experimental implementation paths
are not supported backward-compatibility targets. Prefer one clean current
architecture over maintaining obsolete paths. Breaking changes are allowed
during pre-release development; document them and update current tools.
Preserve existing analysis data and its real provenance whenever technically
justified. Avoid unnecessary inference or invalidation of the current
private full-library analysis. Coordinate the current sidecar contract with
Essentia Similarity and Guidance consumers before publication or activation.
Do not interpret this policy as approval to distribute native binaries or
third-party models; distribution gates remain unchanged.

## Current schema and CLI

New databases use SQLite user_version=4. The only writable catalogue is the
model-independent feature schema: feature_models, feature_tracks,
feature_track_state, feature_decode_diagnostics, feature_decode_messages,
analysis_runs, analysis_attempts, feature_attempt_links, feature_retired_tracks,
and feature_identity_reconciliations. Reconciliation is a normal schema
component, not a lazy extension. No old Mood-specific tables are created.

The obsolete Mood-only scan and db-coverage commands and analyze --db /
--track-key persistence are removed. Use scan-features, inspect-features,
diagnostic-report and the optional guidance coverage audit. Read-only
analyze, embedding-dump and classifier reference probes remain useful for
numerical parity research. They do not form a second database writer.
The generic analyze-features and scan-features paths remain supported.
Report JSON versions, model registry version, feature fingerprints, recipe
identity, inference, DSP and native worker protocol are unchanged. SQLite
schema version is independent of those contracts.

Shared library maintenance orchestrates reconciliation before missing-file
cleanup for both sequential/parallel execution and dry-run. Discovery,
source-path validation, exact matching and cleanup are separately testable.
No runtime semantic profile admission or improvement reanalysis is introduced by this migration. The separate [semantic compatibility review contract](semantic-compatibility-admission.md) does not modify schema v4.

## Migrate the current private database

Do not migrate an open database or interrupt a running scan. Finish the
existing scan, close the scanner and any writers, keep a verified independent
backup (including any pending SQLite journal/WAL via a proper SQLite backup),
then use the new scanner:

    essentia-analyser.exe migrate-db --db "D:\LMS\essentia-fullscan\essentia-provenance.db" --dry-run

    essentia-analyser.exe migrate-db --db "D:\LMS\essentia-fullscan\essentia-provenance.db"

The first invocation is read-only. The second explicitly migrates the
existing sidecar, without opening audio files or loading ONNX models.
A writable scan refuses an unmigrated v3 sidecar; no implicit upgrade.
Migration requires recognized v3 feature tables; checks SQLite quick_check
and foreign_key_check before and after the operation, removes only empty
legacy mood tables and creates missing additive feature/history tables.
The schema change and version update are one transaction. Existing feature
tables are not copied, rewritten or relabelled; preserved row counts are
verified, including runs, attempts, links, archived features and moves.
Existing unknown provenance stays unknown. V4 migration is idempotent.
A populated legacy Mood-only table causes refusal rather than data loss.
If such data is discovered, retain the original database and separately
decide how to import/archive it. V1/v2 databases and unrelated or future
schemas are refused. No speculative legacy conversion.

Migration preview and the read-only v3/v4 diagnostic, feature lookup,
profile and parity evidence readers support existing private evidence.
This is data-transition support, not a commitment to old executables.
Fresh cohort parity remains direct-producing-attempt only. The already
downloaded, pinned v3 private validation package remains separate from
the v4 scanner and should still run against its own fresh test DBs.

## Verification and release boundary

Tests exercise migration with populated feature model, score, state,
diagnostic, warning text, producing attempt, run, retired vector and
relocation tables, comparing all preserved rows and values; read-only
preview, idempotency, invalid schemas and nonempty legacy refusal.
Fixture CI does not validate the actual private NAS/database or native
ONNX results. Do not publish a v4 sidecar to consumers that require v3
until the current consumers accept the new contract. No scanner upgrade
on the production laptop, native build or distribution is implied.
