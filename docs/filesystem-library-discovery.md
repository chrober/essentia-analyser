# Standalone filesystem library discovery

The scanner can discover audio directly from the music directory. No Bliss
database, Lyrion server or exported manifest is needed for this mode.

```powershell
essentia-analyser.exe scan-features `
    --source-root "\\192.168.1.100\music" `
    --db essentia-provenance.db `
    --models-dir models `
    --audio-backend essentia `
    --essentia-worker worker/essentia-worker.exe `
    --decoder-warning-policy accept `
    --workers 8 `
    --dry-run --json
```

The example is a preview, not a command to change a running scan. To reuse an
existing sidecar, select the exact same model files, native worker/deployment
and analysis profile as before. The profile gate is unchanged. Remove
--dry-run only after checking the preview and stopping any other writer.

## Source selection

- --source-root alone: recursive filesystem discovery.
- --bliss-db: legacy explicit catalogue, with optional --source-root and
  --library-root mapping.
- --tracks-file: explicit UTF-8 manifest with required --source-root.

The last two modes preserve their prior selection and ordering behavior.
--library-root is only for Bliss path mapping. --exclude is repeatable and
filesystem-only. Each value is an exact, case-sensitive forward-slash relative
file or directory path, not a glob or a regular expression. A directory
exclusion prunes its entire subtree; excluding Artist/Album does not exclude
Artist/Album Two. No hidden-directory rule is applied implicitly.

The filesystem candidate extensions are MP3, FLAC, WAV/WAVE, M4A, AAC,
OGG/OGA, OPUS, WMA, AIFF/AIF/AIFC, ALAC, APE, WV, MPC, MP2, DSF, DFF, MKA,
AU, TAK, TTA and AC3 (case-insensitive extension matching). This is an audio
candidate filter, not an assertion that every container/codec/channel layout
is supported by every decoder build. Decode failures retain existing reporting.
Cue sheets, playlists, cover art and other noncandidate files are not tracks.

## Identity and safety

Discovery emits exact UTF-8 source-relative keys with forward slashes,
preserving spelling and case, sorted deterministically. This matches the
relative Bliss keys used by the current installation. Absolute or otherwise
different legacy Bliss identities are not automatically translated.
The scanner continues to reuse existing results by its current exact-key,
profile and source-stat checks. The catalogue source and exclusions are
recorded in new run settings, not included in the model key or analysis recipe.

Traversal does not follow descendant symlinks or Windows reparse points
(including junctions). It uses the canonical root for enumeration and checks
discovered path components again before scheduling. This is not an atomic
filesystem snapshot or a security boundary against concurrent filesystem
mutation. Directory/entry read errors abort discovery before opening the
sidecar for writing. Empty discovery fails explicitly. Cooperative cancellation
is checked during enumeration; an OS-level blocked NAS call is not interruptible
by this check. Discovery progress reports directories and audio files observed,
not a fabricated total. The usual scanner errors apply if a selected source
disappears later. The complete sorted key list is held in memory.

By default no absent, excluded or moved track is deleted, retired or relinked based on
discovery. Explicit cleanup is described below. A temporarily inaccessible NAS directory is not deletion evidence.
Changed files at an existing identity retain the existing provenance/retirement
rules. New path identities are treated as new tracks until explicit hash-based
reconciliation is implemented. No automatic pruning or mass reanalysis.
Do not infer a complete live catalogue from a sidecar alone.

The local PowerShell launcher accepts optional -BlissDb and repeatable
-Exclude (array of strings); by default it uses the music directory with a
compatible scanner. It refuses filesystem mode with an older CLI.
Existing -Run/-Resume and output-directory checks remain.

## Remaining work

Read-only comparison of old and new catalogue keys, exact-byte move/rename
reconciliation with original producing-attempt provenance, and explicit
retirement policy are separate work. Semantic profile admission and
improvement-specific reanalysis remain separate from catalogue discovery.
No native DSP or ONNX model changes are required for filesystem discovery.


## Explicit removal of missing files

Add `--remove-missing` to an unrestricted filesystem scan. With
`--dry-run` it counts candidates without altering the database. Without
dry-run it removes active feature rows for confirmed missing paths,
including all model heads and associated state, decoder messages and
active producing-attempt links. Historical runs, attempts, previously
retired vectors, model metadata and legacy mood tables remain untouched.
Removed active vectors themselves are **not archived**; back up the
database first, particularly if you intend to reuse moved/renamed tracks.

This option is disabled by default and incompatible with --bliss-db,
--tracks-file, --exclude and --only-track. It applies to the whole
catalogue independently of --max-new or reanalysis selection. Cleanup
occurs after full discovery and profile checks, before audio analysis;
a later scan failure does not undo committed cleanup.

A missing entry must be absent from the full discovered catalogue and
confirmed missing by filesystem metadata plus readable parent-directory
enumeration. Existing files, skipped links, nonportable keys and ambiguous
paths are retained. The selected root must match recorded source-root
provenance for linked active features, and at least one active exact key
must overlap discovery and still exist. These conservative checks refuse
cleanup for unknown/different roots, empty discovery or zero overlap.
Older unlinked relative keys can be considered within a sidecar with
matching recorded root and overlap. Directory/read errors or cooperative
cancellation during cleanup roll back all active deletions. The filesystem
cannot be made an atomic snapshot; use only with a stable mounted music
root, one scanner writer and a verified backup. No music files are deleted.
A dry-run uses the same checks, does not create or migrate a sidecar.
Summary `missing_cleanup` reports candidate/removed tracks and feature
rows separately, plus retained unverified paths. The PowerShell launcher
supports explicit `-RemoveMissing` with its existing -Run/-Resume contract.


## Exact-byte moves and renames

Use `--reconcile-moved --dry-run` for a read-only preview; omit dry-run to
apply. `--reconcile-moved --remove-missing` first reconciles verified
moves, then removes only remaining confirmed missing paths. Normal
incremental analysis follows both stages. The PowerShell launcher accepts
`-ReconcileMoved`. Both catalogue maintenance operations apply to the
entire unrestricted filesystem catalogue, even with a bounded --max-new.
Reconciliation is incompatible with explicit --reanalyse.

The scanner matches missing active identities against newly discovered
unoccupied paths using stored file size as a prefilter and an independently
computed SHA-256 of original bytes as proof. It requires a one-to-one
match among missing hash owners and candidate new paths, complete requested
heads with exact model keys, valid current state/diagnostic rows and linked
successful producing attempts under the same recorded root. No metadata
heuristics or audio decoding is used. Ambiguous or unverified matching
sources are protected from combined cleanup; ambiguous destinations are
ordinary incremental analysis candidates. Sources without usable size/hash
are also protected in the combined operation. Unlinked legacy features
are not asserted to have known producing provenance. Case-only Windows
renames are conservatively retained, not reconciled, when the old path
still resolves.

For each matched head, a lazy additive schema-v3
`feature_identity_reconciliations` row records the original producing
attempt, model key, exact hash, previous/current path and stat, and previous
relocation ID. The original attempt, run, vectors, model keys and analysis
timestamps are unchanged. Current feature/state/diagnostic/link rows move
transactionally. Repeated moves extend the chain; the updated audit verifies
it from original producing path/stat to current identity. No analysis
attempt is fabricated. A fresh actual analysis uses its own attempt.
The schema addition is created only on the first successful move; older
scanner writers deliberately reject unknown tables. Existing external
consumers which assume identical active/producing paths must be updated
before publishing such a sidecar. The fresh-cohort parity and cancellation
test tools intentionally still require directly produced rows.
Reconciliation and cleanup are separate transactions; a later failure
does not undo a completed reconciliation. Back up the DB and use a stable
mounted root with one writer. No source audio is modified. No semantic
profile migration is authorized.
