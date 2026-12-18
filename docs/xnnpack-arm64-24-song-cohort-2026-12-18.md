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
  The follow-up message review and independent FFmpeg duration check are
  described below; neither establishes that all decoded samples are intact.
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

1. Preserve and surface accepted decoder warnings; the follow-up below
   narrows the concern but does not establish that the six files are clean
   or justify changing `--decoder-warning-policy`.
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

## Six-track decoder follow-up — 2026-12-18

The user-supplied `decoder-warning-review.json` reports PASS for a
read-only inspection of the four cohort databases. All four provider
runs identified the same six tracks and the same warning content, one
per track: `AudioLoader: avcodec_send_packet error: Invalid data found
when processing input`. This is evidence against an XNNPACK-specific
warning; it is not proof of the cause or of lossless decoding.

The user-supplied `decoder-audio-check-20261218-181541.json` reports
CHECKED for six subsequent Pi checks using separately installed FFmpeg
and FFprobe. Both programs returned zero for each track. Decoded PCM
was 8–48 ms shorter than the reported stream duration, with FFmpeg
stderr containing two or three lines per file. The report intentionally
records counts only, not stderr text; we cannot determine whether these
messages correspond to the native Essentia warning. Size and mtime
observations remained unchanged; this is not a byte-for-byte proof.

These checks make a large duration loss less likely in the independent
FFmpeg decode. FFmpeg duration estimates, MP3 padding and gapless
handling can cause differences, and small missing samples, corruption,
concealment or differences in Essentia's actual PCM remain possible.
No claim is made that warnings are harmless, the files are undamaged,
or that Essentia and FFmpeg decoded identical samples. Do not remove
or suppress accepted-warning diagnostics on this evidence.

The reports retain only hashed identifiers, not music paths. The review
was read-only; the second check opened the six audio files read-only.
The candidate remains experimental. No new compatibility admission,
production database access or release approval follows.

## Remaining independently scoped decisions

- **Feature reuse and interoperability:** CPU and XNNPACK profiles have
  distinct fingerprints; same-provider replay does not test cross-provider
  reuse or Windows↔ARM64 interoperability. Before any such admission,
  compare identified recipes, source identity and actual outputs on a
  separately selected representative cohort, including embeddings and
  the intended downstream similarity behavior where applicable. Declare
  tolerances and acceptance criteria before evaluation and review the
  runtime admission contract and both update directions. No threshold or
  automatic admission is granted by the present report.
- **Distribution:** inventory the exact candidate's Rust/ORT/XNNPACK
  scanner and the separate Essentia/FFmpeg worker, transitive notices,
  source/build provenance, model rights and actual package contents.
  The existing Rust inventory is evidence toward, not completion of, this
  work. The exact public scanner artifact and its applicable obligations
  must also be assessed; an artifact can be public without a formal release.
  Respect the project community mission and existing scope-aware policy.
- **Platform reach:** the target is generic ARM64 Linux, but the current
  real-audio evidence is for one piCorePlayer host and a 24-MP3 cohort.
  Review ELF/runtime closure, supported ABI and other target environments
  before broad support claims. Sampled resource figures are not maxima.

See [cross-platform interoperability](cross-platform-library-interoperability.md),
[ARM64 Rust distribution review](arm64-rust-distribution-review.md), and
[community project policy](community-project-policy.md).
