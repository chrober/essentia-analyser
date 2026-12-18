# XNNPACK scanner candidate

This branch is based on the current main scanner, not the experimental batch path. Batch size remains one. Build capability: Cargo feature `xnnpack` (Linux ARM64 candidate only), with the pinned ORT 1.31.0 source and static XNNPACK SDK. The historical CPU provider remains default and keeps its existing session options and model fingerprint calculation.

Both analyze-features and scan-features accept `--inference-provider cpu|xnnpack`. XNNPACK requires --threads 1, creates one independent encoder/head session set per existing scan worker, disables ORT intra-op spinning and requests one XNNPACK thread. Registration failure is fatal; normal unsupported operators can still run on CPU. Existing --workers fixed/auto/auto-N, cancellation, progress, source guards and audio frontend settings are unchanged. In current main auto-N can restrict scanner/native-child CPU affinity; this was not tested by the earlier independent X4 worker benchmark.

XNNPACK results are deliberately isolated: model hashes include the exact scanner executable SHA256 under inference_runtime_xnnpack_v1_executable_sha256, so CPU and candidate fingerprints (and different candidate executable builds) differ. Scan history records the provider and xnnpack-single-thread-v1 recipe marker. Standalone XNNPACK cannot persist directly; use a separate candidate database for scan-features. Existing profile-conflict gates apply. Admission, reanalysis/migration, remove-missing, moved-track reconciliation and embedding export are forbidden for the candidate. Do not use the historical music database in a target test. This intentionally conservative identity policy is not the final semantic compatibility/admission design. CPU legacy recipe digest stays unchanged.

Qualification: public compile/test-only workflow in essentia-ort-build uses the actual relocated static archive layout, locked Cargo dependencies, synthetic Conv test in the actual Rust session builder, existing Rust tests, and CLI/ELF checks. No proprietary models or audio, native Essentia/FFmpeg worker, private SDK or user database. No distribution or default-provider approval. Before deployment, qualify a small isolated Pi scan and numeric compatibility of the new public SDK and current scanner; independently review applicable dependency notices and any artifact-specific distribution obligations. Do not merge this branch or reanalyse the existing library on these preliminary results.

## piCorePlayer direct-start smoke — 2026-12-18

The user-supplied `public-arm64-smoke.json` reports `PASS` for the
publicly qualified scanner from producer run 50265288660, revision
da8894b6eb3b31159997af0cfaffb616e5630697, binary SHA256
`3ed24311fa9cbcd0a1d3f5bb4ede5e9c6872971cf4a6848000be12b820b855fd`.
On the actual Raspberry Pi, the direct executable launch and
`scan-features --help` provider CLI check succeeded. Temporary target
staging was removed (`target_stage=null`). The report explicitly states
`music_accessed=false`, `database_accessed=false`,
`native_worker_launched=false`, and `inference_performed=false`.

This is a runtime/CLI gate only, **not** a demonstration that the
encoder, the native PCM-streaming Essentia worker, two-worker execution,
incremental SQLite writes, or numerical compatibility work on the target.
No historical feature admission, binary release or distribution approval
follows from it. Next use the exact locally cached scanner together with
the frozen, already hash-verified B0 model/worker inputs in a strictly
isolated Pi staging directory. Execute a bounded four-track CPU/XNNPACK
scan using distinct new SQLite databases; verify score/patch/audio
identity and incremental skip. No new native ORT build is needed.
