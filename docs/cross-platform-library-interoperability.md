# Cross-platform library interoperability

## Goal and scope

Users may perform an initial full analysis on a Windows x86-64 workstation
and later update the same feature catalogue on an ARM Linux system (including
Raspberry Pi), or alternate between these platforms. Audio may be exposed
through SMB on Windows and NFS on Linux. SQLite connections are **local
filesystem only**. Transfer of a closed consistent sidecar or a SQLite backup
between hosts is outside the scanner's analysis contract. No database access
over SMB/NFS, distributed SQLite writer, remote locking design, or network
journal-mode experiment is needed for this workstream.

The same portable library may have different mount roots on different hosts.
Keep original producing evidence; do not make platform-specific artifacts
appear identical or automatically authorize reanalysis.

## Current implementation audit

| Contract | Current implementation | Required change or evidence |
| --- | --- | --- |
| Track identity | Filesystem discovery uses exact root-relative keys and forward slashes. | Verify key equality, case and Unicode spelling on both mounts. No basename, case-folding or absolute-root substitution heuristic. |
| Source content | Whole-file SHA-256 and length are portable for the same bytes. | Compare actual samples across hosts before assuming identical presentation. |
| Source stat | Size and nanoseconds since Unix epoch; exact comparisons in incremental and admission paths. | Measure observed timestamp differences. Do not silently round or add a tolerance. |
| Transient source identity | Unix device/inode; experimental Windows 128-bit and 64-bit handle identities. | Keep these local to an in-flight check. Never persist as cross-host IDs, compare SMB IDs to NFS IDs, or infer stable library identity from them. |
| Analysis profile | Exact model keys include native worker and deployment hashes; semantic family deliberately excludes those known binary identity fields. | Same family alone is not numerical parity. Compare the actual Windows/Linux recipes and native builds. |
| Runtime admission | Source and target are currently required to have the same OS/architecture; actual target executable, recipe and platform are pinned. | Preserve this restriction until cross-platform evidence and a separately reviewed admission contract exist. |
| Cleanup | Historical producing roots are canonicalized on the current host and must equal the selected root. | Add a reviewed portable library identity and explicit per-host root binding before permitting cross-host destructive cleanup. |
| Reconciliation | Exact-byte/provenance checks; no basename heuristic. | Revalidate when roots and stat presentation differ. |
| Consumers | Exact feature fingerprints are meaningful; one active head per track/model in v4. | Validate reader policy for any explicitly reviewed mixed-profile catalogue before publishing it. |

Relevant source: `src/library_discovery.rs`, `src/batch.rs`,
`src/source_guard.rs`, `src/storage.rs`, `src/features.rs`,
`src/profile_identity.rs`, `src/semantic_admission.rs`,
`src/missing_cleanup.rs` and `src/track_reconciliation.rs`.

## Ordered validation gates

### A. Identical bounded source observations

Use one private immutable relative-key manifest for both hosts. Include
expected byte length, original stored mtime in nanoseconds, and full-file
SHA-256. Observe the same files on the Windows SMB mount and Linux NFS mount
without SQLite, decoder or ONNX access. Record the manifest SHA-256, local
platform, observation status, exact size, mtime and digest per sample.
Compare the two reports by sample index and exact manifest identity.

Distinguish exact stored bytes/stat, exact stored bytes with different stat,
same currently observed bytes that differ from stored bytes, different
observed bytes, and unverified pairs. Distinguish cross-host timestamp
differences from differences against the historical producing timestamp.
A missing or unreadable source is unverified, not deletion evidence. Do not
export paths, mount names, device numbers, inodes or file IDs in the
comparison summary. Stable sequential observations are not an atomic
snapshot of two mounts. If a mismatch is seen, investigate edits and
presentation separately; never infer protocol causation from a single pair.

The bounded `scripts/cross_platform_source_check.py` diagnostic accepts
the existing `{"tracks":[{"track":...,"file_size":...,"modified_ns":...,"sha256":...}]}`
manifest shape, 1..32 tracks, up to 64 MiB expected size per track and 2 GiB
planned bytes, with optional independently trusted manifest pin. It refuses
nonportable keys, links/reparse points, unexpected file types and changed
size, uses bounded reads and local stat checks, and creates a new report
outside the audio tree. It is not a replacement for the Rust source guard.
Do not place manifests or observation reports with content hashes in public
repositories.

### B. Controlled actual cross-platform analysis parity

Follow the [Bliss-aligned ARM64 build qualification](arm64-build-qualification.md)
for the container baseline, actual ARM execution and native deployment gates.

First establish the actual ARM build and deployment inventory on the
target architecture; do not substitute x86 emulation or Linux x86 CI for
Raspberry Pi evidence. Pin scanner source/executable, native worker and
deployment, model files and labels, decoder/FFmpeg/Essentia dependencies,
ONNX Runtime version/providers, effective inference threads, preprocessing
and enabled improvements. Record source OS/architecture and exact keys
independently. Compare identical sampled source bytes and diagnostics,
patch counts, and all 87 genre plus 56 mood/theme outputs, including
ordinary clean files, long tracks, different formats and warned/recovery
cases as separate evidence classes. Start with the same supported PCM
recipe on both platforms; historical buffered Windows evidence is a
separate compatibility problem. No assumption of exact float equality.
Report exact equality first and characterize numerical deviations and
downstream ranking impact if any. Do not select an arbitrary tolerance or
relax the current exact-evidence gate without explicit review. Work with
isolated local cohort sidecars; do not mutate the historical library.

The [14 December 2026 MP3 observation checkpoint](mp3-cross-platform-performance-baseline.md) records bounded Windows/ARM64 inference and ranking evidence and the performance handoff. This does not close gate C; the observed music mount on the Pi was CIFS/SMB, not verified NFS. Protocol examples above are not an observation of that installation.

### C. Explicit reviewed compatibility, both update directions

Support alternating local updates without forcing a complete reanalysis.
Review each directed source-to-target combination against exact producing
identities and an explicitly pinned target, using agreed evidence scope.
Do not infer transitivity or automatically infer a reverse authorization
from a one-way policy. Do not remove OS/architecture checks globally.
If distinct recipes are numerically compatible, retain the original
worker/model keys, vectors, producing attempt, diagnostics and historical
source stat; use a separately documented compatibility decision.
Consumer selection must be tested on a mixed-platform sidecar before
production. The existing Windows-only review does not authorize Linux
reuse, and the same-family key is not an admission policy.

If observed timestamp presentation differs but full content is unchanged,
design separate current source observations without rewriting historical
producing stat. Validate exact hash, both heads and provenance before
allowing reuse; no broad timestamp tolerance, no weakening of content
verification and no reanalysis caused solely by a verified presentation
difference. Repeated alternating updates should not oscillate the stored
producing metadata.

### D. Portable library binding and maintenance

Design a stable explicitly configured library identity with per-host root
bindings; path spelling is not proof of shared identity. Preserve original
root and platform in analysis runs. Do not retrofit missing provenance by
rewriting historical run settings. Require full discovery, verified
binding and surviving content anchors before destructive cleanup. Keep
cross-root `--remove-missing` fail-closed until this is reviewed. Include
wrong-root, partial/offline mount, case collision, symlink/reparse and
changed-content negative controls. Reconciliation remains content-based.

### E. Further performance work

Resume path-validation and bounded parallel verification experiments
after establishing portability and deployment requirements. Current
Windows identity candidates remain diagnostics only; no automatic API
fallback or persistent file-ID cache. Select by supported filesystem
semantics, not hardware model or NAS brand. No production activation
follows from this roadmap.

## Acceptance scenario

A closed Windows-produced local sidecar is transferred to Linux, opened
locally, and the same root-relative library is incrementally scanned
using its NFS mount. Compatible unchanged tracks are reused under
reviewed policy, new/changed tracks obtain truthful Linux producing
provenance, and unverified tracks are retained rather than implicitly
replaced. After consistent local handoff back to Windows, the analogous
reverse scan works without an unnecessary full reanalysis or destructive
cleanup. Explicitly test both directions on disposable copies first.
SQLite file format portability is not the same as analysis compatibility.
