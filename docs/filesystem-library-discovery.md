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

No absent, excluded or moved track is deleted, retired or relinked based on
discovery. A temporarily inaccessible NAS directory is not deletion evidence.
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
