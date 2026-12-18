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

## Four-track real MP3 CPU/XNNPACK comparison — 2026-12-18

The second real-scan attempt on piCorePlayer 11.1.0 produced an uploaded
`essentia-public-arm64-real-scan-host-v1` report with `status: PASS`.
It used the exact publicly qualified scanner SHA256
`3ed24311fa9cbcd0a1d3f5bb4ede5e9c6872971cf4a6848000be12b820b855fd`
and pinned private B0 native worker bundle SHA256
`33ce0af55971086a6aaef1f9a9fdd4ecae259303827276e2d34e533a08f0385a`.
The two independent newly created SQLite v4 feature databases each
contain **8 heads** (four tracks × moodtheme and genre), with the
expected distinct CPU/XNNPACK profile keys, identical source-audio hashes
and identical patch counts per corresponding head.

| Measurement | CPU provider | XNNPACK candidate |
| --- | ---: | ---: |
| 4-song wall time, host runner (seconds) | 63.162 | 49.145 |
| Scanner elapsed (seconds) | 62.580 | 48.554 |
| Cumulative ONNX inference (worker-seconds) | 116.757 | 88.299 |
| Cumulative decoding (worker-seconds) | 17.484 | 19.132 |
| Workers / ORT threads | 2 / 1 | 2 / 1 |
| New songs / failures | 4 / 0 | 4 / 0 |
| Decoder warnings accepted (songs) | 2 | 2 |
| Max sampled process-tree private memory (MiB) | 130.71 | 211.16 |

**Observed speedups:** 1.285× wall-clock (22.2% less total time) and
1.322× cumulative inference (24.4% less cumulative inference time).
The peak sampled process-tree private memory increased by ~80.45 MiB
for XNNPACK, although system available memory stayed above 2.6 GiB.
Resource estimates from a four-song run are preliminary and workload-dependent.

Across **572 stored float32 scores**, 499 bitwise values differed, but
the maximum absolute deviation was just
`5.960464477539063e-08` for both model heads. The comparison validates
same-source / same-patch *experimental* numerical agreement; it does not
automatically authorize historical feature reuse or identity equivalence.
The follow-up incremental XNNPACK run analyzed 0 tracks, retained all 4
as up-to-date, initialized 0 model sessions and completed in 2.652 s;
its separate database now records 2 analysis runs.

The host report confirms `existing_database_accessed=false`,
`historical_feature_admission_performed=false` and
`distribution_approved=false`. The two independent native runs each
reported two decoder-warning-accepted tracks, whose messages were not
included in the host summary and merit separate examination. Only four
real MP3 sources have been tested, with a single CPU-then-XNNPACK order.
Do not generalize the 1.285× speedup to a 65k-track scan or promote this
candidate into the default provider on these data alone.

Next qualification: a bounded, more diverse cohort with repeats and
reversed provider order, independent SQLite evidence, score/ranking
concordance, and explicit wall-time/resource comparisons. All tests must
remain outside the production feature DB and must not trigger full
library discovery.

## Twenty-four-track ABBA cohort — PASS (2026-12-18)

The user-supplied `cohort-report.json` confirms four complete, isolated,
two-worker real-audio scans over 24 selected MP3s (CPU A, XNNPACK A,
XNNPACK B, CPU B), followed by successful CPU and XNNPACK incremental
replays. Every full run analyzed 24 tracks with zero failures; every
separate SQLite v4 database stored 48 MoodTheme/Genre heads.

Average full-scan wall time: **741.049 s CPU vs 581.233 s XNNPACK**
(**1.275× speedup**, **21.57% elapsed-time reduction**). Peak sampled
process-tree private memory: approximately **144 MiB CPU vs 201 MiB
XNNPACK** (+57 MiB). Each provider reproduced its own 3,432 class
scores *bit-for-bit* in its independent repeat. Cross-provider max
absolute float32 deviation was `1.341104507446289e-07`; all 48
Top-1 predictions and Top-3 class sets stayed unchanged. Exploratory
classification-score nearest-neighbor identity also stayed unchanged
for both heads. All four runs observed the same six MP3s with
accepted native-decoder warnings; the follow-up message review and
independent FFmpeg duration check are documented in the cohort report.
Both incremental replay scans skipped all 24 tracks without initializing
models.

**The engineering gate is now passed**, but the report explicitly
retains `numeric_compatibility_admitted=false` and
`distribution_approved=false`. Class-score parity does not prove
1280D embedding equivalence or validate Lyrion's actual similarity
metric. No production database was accessed, no historical feature
admission occurred and no full-library scan was requested.

See `docs/xnnpack-arm64-24-song-cohort-2026-12-18.md` for the
reproducible measurements, provenance, resource caveats and next gates.
