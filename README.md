# Essentia Analyser

Experimental decoder-warning guard: see [per-track native decoder diagnostics and retry policy](docs/native-decoder-warning-guard.md). This branch retains compatibility with the existing verified EFW1 worker bundle.

Portable offline **Rust + original Essentia C++ audio feature analyser**. This is the dedicated application repository extracted from [`bliss-mood-poc`](https://github.com/chrober/bliss-mood-poc). The latter remains an independent research and experiment laboratory (WP1 General Metric, WP2 Personal Metric, WP3 Bliss↔Essentia relationships).

## Mission: free and open source for the Lyrion community

**This is a non-commercial community project, not a commercial product.** Its code, development, documentation and intended end-user availability are oriented toward the **Lyrion Music Server community**, freely accessible and free of charge. We are not planning a paid edition, a closed-source product or a commercial model service.

We want to make offline music-feature analysis practical for community members on Windows, Linux, macOS and smaller systems where technically supported. The scanner, [Essentia Similarity](https://github.com/chrober/essentia-similarity) and the optional Lyrion Guidance integration remain **separate repositories with distinct responsibilities**. [`bliss-mood-poc`](https://github.com/chrober/bliss-mood-poc) stays the general research laboratory; **no repository merge is proposed**.

Our own source is MIT-licensed (subject to source provenance review); that licence permits downstream commercial reuse even though **we do not intend commercial use**. Essentia C++ (AGPL), FFmpeg and the separately supplied MTG/ONNX model weights retain their **own** terms. In particular, the external model weights must **not** be described as MIT/OSI-open-source merely because the project is free and open source. Noncommercial intent does not exempt a publicly redistributed native binary package from licence compliance.

**Read the [community mission and distribution policy](docs/community-project-policy.md)** for the project's intended use, source-first installation strategy, free community binary goals and precise separation between development and package-release checks.

## Applications included

- **`essentia-analyser`** (`essentia-analyser.exe` on Windows): existing Rust CLI for decoding/analysis orchestration, persistent feature extraction, bounded fixed and auto worker parallelism, ONNX Runtime, model fingerprinting and SQLite sidecars. The CLI binary and Cargo package now use the repository's own name. The feature scanner is the only supported persistent analysis path; read-only diagnostic probes remain available.
- **`essentia-worker`** (`essentia-worker.exe` on Windows): existing *original Essentia C++* worker source in `native/essentia_cpp_worker.cpp`. Compiled independently using CMake against a separately provisioned pinned upstream MTG Essentia library and native codec dependencies. On-demand when the CLI selects `--audio-backend essentia --essentia-worker <path>`.

These binaries are **not** produced together automatically by `cargo build`. The C++ worker has its own prerequisites and build pipeline. Neither application is part of `essentia-similarity`: that independent project consumes **precomputed features**, not audio files or ONNX weights.

## Application architecture and CLI

The current Rust CLI is `essentia-analyser` (formerly `bliss-mood`); the native CMake worker target is `essentia-worker`. The current writable database is schema v4. Existing v3 feature databases require explicit migration without recomputing features. See [pre-release compatibility and database migration](docs/schema-v4-consolidation.md). The historical [executable renaming](docs/executable-renaming.md) document describes the earlier extraction, not the current CLI contract.

```bash
cargo test --locked
cargo build --release --locked
cargo run --locked -- scan-features --help
# Windows after cargo build: .\\target\\release\\essentia-analyser.exe
```

To use the original C++ worker, build it with the separately provisioned upstream Essentia and compiler/toolchain described in [`native/README.md`](native/README.md); then pass it explicitly to the Rust CLI. FFmpeg/ffprobe and the independently obtained ONNX model files are prerequisites as documented in the scanner's existing workflow. No third-party audio or ONNX files are vendored.

## Distribution and licenses

**Current packaging gate (30 Oct 2026): `distribution_release_status=BLOCKED`, `release_approved=false` for an unaudited public native bundle.** This does **not** block continued open-source development or the aim of convenient, free community releases. The sources are publicly available; **a distributable bundle of original Essentia/FFmpeg/worker/DLL binaries or third-party MTG models is not yet approved**. The [current license and distribution audit](docs/licensing-compliance-review-20261030.md) records the actual MIT/AGPL/FFmpeg/Creative-Commons distinctions, the 17 historic native notice gaps, the model-license page conflict, and the exact steps before any binary release. Model downloads by end users do not waive model terms or automatically resolve the program-combination question.

**Caution:** Successful compilation and numerical parity do **not** grant permission to redistribute upstream Essentia, FFmpeg, runtime DLLs, audio datasets or third-party ONNX models. This public repository is source-only. The native Essentia/FFmpeg dependency inventory and license notices require separate approval. Prior public development artifact packaging is not automatically authorized. See [licensing strategy](docs/essentia-licensing-distribution-strategy.md), [release qualification](docs/release-qualification-gates.md), and [extraction provenance](docs/extraction-provenance.md).

The previous `.github/workflows` are **not automatically enabled** here. The new CI runs only unit/fixture tests and compiler checks: **no C++ upstream Essentia distribution, model downloads, Windows DLL package uploads or published release artifacts**.

## Ecosystem boundaries

| Repository | Owner |
| --- | --- |
| [`essentia-analyser`](https://github.com/chrober/essentia-analyser) | Audio decoding / native worker orchestration / ONNX inference / SQLite v4 feature production |
| [`essentia-similarity`](https://github.com/chrober/essentia-similarity) | Generic reusable scoring core / read-only feature store / Shadow evaluator |
| [`bliss-mood-poc`](https://github.com/chrober/bliss-mood-poc) | Research laboratory: all exploratory studies, benchmarks, WP1/WP2/WP3 |
| [`bliss-guidance-essentia`](https://github.com/chrober/bliss-guidance-essentia) | Native Bliss SPI v2 provider (currently shadow-neutral) |
| [`lms-guidance-essentia`](https://github.com/chrober/lms-guidance-essentia) | Lyrion installation/provider UI (not implemented yet) |

**Cutover policy:** Develop application fixes here *after* accepting extraction parity; keep historical research reproducible in `bliss-mood-poc` without deleting its old scanner source. A compatible sidecar format is a versioned data contract, not a reason to couple the two Cargo build graphs.

Opt-in reanalysis and analysis-attempt provenance: see [analysis provenance and reanalysis](docs/analysis-provenance-reanalysis.md). An analyser/profile update is not permission to automatically replace existing results.

Scan reporting: `scan-features --progress detailed|status|quiet` selects console presentation without changing persisted diagnostics or feature identity. See [scan progress modes](docs/scan-progress.md).

Read-only diagnostic taxonomy: `diagnostic-report --db features.db --json` summarizes existing warnings and failed attempts using stable codes. See [diagnostic inventory](docs/diagnostic-inventory.md).

Structured progress: `scan-features --progress-events new-run.jsonl` writes independent JSONL snapshots; `--lms-notify-port PORT --progress-run-id ID` enables optional loopback Lyrion notifications. See [scan event protocol](docs/scan-event-protocol.md).

Read-only profile comparison: `profile-report --db features.db` with the intended model/backend arguments. New runs record recipe and semantic-family identities separately from exact model keys. See [profile identity contract](docs/profile-identity-contract.md).

Semantic compatibility admission review: [explicit, directional profile review contract](docs/semantic-compatibility-admission.md). The private `scripts/review_profile_admission.py` tool recomputes exact paired evidence and independently hashes cohort audio before preparing or verifying a review. Explicit scanner runtime policy is supported only with a separately verified and pinned decision; no actual production approval or automatic profile bypass is enabled.

Cross-platform catalogue updates: see [Windows/Linux library interoperability](docs/cross-platform-library-interoperability.md). The design assumes local SQLite access and separate SMB/NFS audio roots; the bounded source observation tool is diagnostic, not cross-platform admission approval.

Plan recovery cohorts without decoding: `improvement-report --db features.db --include-tracks`. Explicit `--reanalyse improved` selects previously failed tracks for a chosen experimental container-recovery or native streaming mode. Packet recovery remains report-only. See [improvement-specific reanalysis](docs/improvement-selection.md).

Cooperative stopping: add `--cancel-file <fresh-private-path>` and create that marker to request a safe stop. See [scan cancellation](docs/scan-cancellation.md).

Experimental opt-in container recovery: add `--container-recovery` with the native backend and explicit `--decoder-warning-policy accept`. Use a separate test sidecar; exact profile identity changes only when enabled. See [container recovery v1](docs/container-recovery-v1.md) for admission, provenance and validation limits.

Experimental opt-in native patch streaming: add `--native-patch-streaming` with an EFW2-capable native worker and an explicit decoder warning policy. Do not combine with `--container-recovery`. See [native patch streaming v1](docs/native-patch-streaming-v1.md) for validation and activation limits.

Experimental native PCM streaming: `--native-pcm-streaming` selects the validated native streaming DSP prototype through the guarded EFW2 scanner path. Off by default; distinct profile, matching worker required, no mixed improvement modes. See [native PCM streaming](docs/native-audio-streaming-prototype.md) for private ONNX/SQLite validation and remaining activation gates.

### Windows scan scheduling priority

`scan-features --priority` accepts `low` (Windows Idle), `below-normal`, `normal`, `above-normal`, and `high` (Windows High). Explicit selection applies to the scanner and its native Essentia children, with actual Windows classes checked after launch. `low` is reported as requested `low` and effective class `idle`. The `scripts/start-guidance-library-scan.ps1` wrapper accepts the same values. High priority can make other applications less responsive under CPU contention; it does not change worker count or analysis results. Realtime priority is intentionally unsupported. Omitting the flag retains existing scheduling (auto uses below-normal; fixed workers leave the scanner priority unchanged). The option remains Windows-only; dry-run does not change scheduling.

### Standalone music folder discovery

`scan-features --source-root <music-directory> --db <features.db>` discovers audio recursively when neither `--bliss-db` nor `--tracks-file` is specified. Bliss and explicit manifests remain supported. See [filesystem discovery](docs/filesystem-library-discovery.md). Existing relative keys and profile checks remain unchanged. No absent tracks are deleted by default or automatically relinked. Explicit `--remove-missing` enables confirmed missing-path cleanup; combine with `--dry-run` to preview.

Exact-byte move/rename reconciliation: `--reconcile-moved` reuses verified active feature vectors before optional `--remove-missing`. Preview both with `--dry-run`. See [the catalogue maintenance contract](docs/filesystem-library-discovery.md#exact-byte-moves-and-renames) before publishing a reconciled sidecar.

Multiple direct semantic compatibility approvals can be packaged in a pinned runtime policy bundle; every track must satisfy one complete policy against the same target. See [multi-profile admission](docs/semantic-compatibility-admission.md#multiple-independently-reviewed-source-profiles). No implicit recovery or transitive admission.
