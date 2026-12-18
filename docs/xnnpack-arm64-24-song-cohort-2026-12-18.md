# ARM64 XNNPACK: 24-track ABBA real-audio cohort — 2026-12-18

## Decision summary

**Result: PASS as an experimental Linux ARM64 scanner candidate, not an
admission or release authorization.** Two independent runs of each inference
provider completed all 24 native-Essentia-PCM-streamed MP3 sources, with no
analysis failures. XNNPACK was approximately **1.275× faster end-to-end** than
CPU on this frozen cohort. Corresponding saved MoodTheme and Genre scores
differed only at very small float32 magnitudes, and the top-class/nearest-
neighbor exploratory checks were unchanged. Both providers independently
replayed the same 24-song manifest with zero reanalysis.

The source of evidence is the user-supplied `cohort-report.json`, schema
`essentia-public-arm64-cohort-host-v1`, `status=PASS`.
The analysis used 24 hashed, preselected tracks from the frozen B0
manifest; full-library discovery was **not** requested.

## Pinned provenance and isolation

- Scanner SHA256:
  `3ed24311fa9cbcd0a1d3f5bb4ede5e9c6872971cf4a6848000be12b820b855fd`
  (public ARM64 scanner qualified by `chrober/essentia-ort-build`,
  workflow run `50265288660`).
- Private B0 native-worker bundle SHA256:
  `33ce0af55971086a6aaef1f9a9fdd4ecae259303827276e2d34e533a08f0385a`.
- Model heads: `moodtheme` (56 class scores), `genre` (87 scores);
  143 scores/song, 3,432 scores/provider-run.
- Four physically separate new SQLite v4 databases: `cpu_a`,
  `xnnpack_a`, `xnnpack_b`, `cpu_b`. Each has 48 feature head rows
  (24 × 2). The A databases each have two analysis-run records
  because of the incremental replay; the B databases each have one.
- Fixed two scanner workers and one ORT intra-op thread per worker.
  Explicit `--inference-provider xnnpack`; normal operators unsupported
  by XNNPACK can still execute in ORT's CPU fallback.
- Input and profile fingerprints were independently checked.
  Corresponding audio SHA256 and analyzed-patch counts matched.
- User-reported flags:
  `existing_database_accessed=false`,
  `historical_feature_admission_performed=false`,
  `numeric_compatibility_admitted=false`,
  `distribution_approved=false`.

## Performance

| Run | Host wall time (s) | Cumulative ONNX inference (worker-s) | Native decode (worker-s) | Peak sampled process-tree private memory (MiB) |
| --- | ---: | ---: | ---: | ---: |
| CPU A | 744.651 | 1,442.672 | 207.490 | 143.781 |
| XNNPACK A | 580.541 | 1,119.634 | 246.882 | 198.863 |
| XNNPACK B | 581.924 | 1,124.300 | 252.996 | 203.609 |
| CPU B | 737.447 | 1,429.681 | 199.194 | 143.730 |
| CPU average | **741.049** | **1,436.176** | **203.342** | **143.756** |
| XNNPACK average | **581.233** | **1,121.967** | **249.939** | **201.236** |

- End-to-end speedup: `741.049 / 581.2325 = 1.2749614×`.
  Elapsed-time reduction: **21.57%** (~159.82 s saved for 24 songs).
- Cumulative inference speedup: **1.28005×**, 21.88% less cumulative
  inference time. These cumulative timings overlap across concurrent
  workers; **do not sum** as sequential wall-clock phases.
- A/B repeat variation relative to mean: CPU wall ~0.97%, XNNPACK
  wall ~0.24%. The reversed order does not show a large drift effect.
- Cumulative decode timing is **higher** for XNNPACK (~249.94 vs
  203.34 worker-s, +22.9%). This is an observation, **not** proof
  that XNNPACK changes decode quality or execution semantics. Concurrent
  resource pressure/timing overlap needs profiling before attributing it.
- Average peak sampled process-tree private memory is **201.24 MiB**
  under XNNPACK vs **143.76 MiB** under CPU (+57.48 MiB, ~40%).
  This is a sampled estimate, not guaranteed maximum RSS or complete
  process-tree accounting. Minimum observed system available memory
  was ~2,602 MiB (XNNPACK B); no evidence of RAM exhaustion.
- Telemetry reports `peak_active_analyses=2` and
  `native_child_processes_max=1`. The latter is a **sampled child-registry
  count at resource-monitor events**, not evidence that the scanner
  launches only one worker. If peak aggregate memory becomes a
  scaling constraint, improve/validate the concurrent-child sampler.

## Classification score fidelity and repeatability

For both `cpu_a vs xnnpack_a` and `cpu_b vs xnnpack_b`:
- 3,432 finite float32 scores compared (all 24 song/head pairs).
- 2,924 values bitwise different, 508 exactly equal.
- Maximum absolute difference:
  `1.341104507446289e-07`, in both Genre and MoodTheme.
- Mean absolute difference:
  `4.868895084570577e-09`.
- Zero changed Top-1 heads and zero changed Top-3 class *sets*
  across 48 song/head pairs.
- Within-provider CPU A/B and XNNPACK A/B: **zero changed values**,
  exactly reproducible score blobs across all 3,432 values.
- Exploratory cosine-neighbor comparison over the *classification*
  scores: **0 nearest-neighbor changes** for both Genre and MoodTheme;
  max similarity differences ~`1.89e-07` and `1.20e-07`,
  respectively. This is **not the Lyrion similarity metric**; it
  does not validate 1280-dimensional embedding parity, Bliss feature
  associations or a general/personal metric.

## Native decoding, incremental scanning and safety

- All four full runs: 24 analyzed, 0 failures, 0 missing files,
  0 rejected by decoder and **6 tracks with accepted decoder warnings**.
  Exactly the same six hashed track identities have warning records
  for each provider/run, with 12 warning head rows per database.
  Warning contents and possible semantic effects were not included
  in this summary; review the stored diagnostic messages separately.
- CPU and XNNPACK separate incremental replays: **0 newly analyzed**,
  **24 up-to-date**, **0 model sessions initialized**, no native child
  processes, 2.638 and 2.874 s total respectively.
- Existing production feature database was not accessed.
- No historical feature identity/admission, cross-profile
  substitution, automatic migration or distribution was approved.

## Interpretation and next gate

The experimental XNNPACK execution provider now has strong *engineering*
evidence of reproducibility, numerical stability at the **classification
score** level, and moderate acceleration for this native ARM64 workflow.
The 24-source cohort and four measured runs are not enough to claim
a universal speedup, cross-platform equivalence, true topological model-
operator XNNPACK coverage, full embedding parity, or safe replacement of
historical CPU features.

Do **not** rerun a full music library or merge the experimental provider
to main solely on this evidence. Recommended next work, in order:

1. Inspect the stored six-track native decoder warning messages and
   establish whether they are harmless/expected or require tightening
   `--decoder-warning-policy`.
2. Document and enforce the release/distribution license gates for the
   public ORT/XNNPACK SDK, native Essentia/FFmpeg worker, Rust crates,
   model assets and third-party notices. A technically working scanner
   is not an approved distributable.
3. For any proposed *semantic* CPU↔XNNPACK profile equivalence,
   explicitly validate 1280D song embeddings and downstream actual
   Lyrion similarity outputs, on a representative and independently
   chosen cohort, with predeclared quantitative tolerances. The small
   class-score differences alone cannot authorize cache reuse.
4. Only when the above are addressed, benchmark workload- and
   hardware-adaptive concurrency (not a Pi-specific magic worker
   constant), with per-process memory and user workload interference
   monitored. Preserve fixed-worker mode and default CPU behavior
   during candidate development.

This evidence supersedes the earlier outstanding 4-track target test
gate in `docs/xnnpack-scanner-candidate.md`; that earlier test remains
a useful historical first qualification checkpoint.
