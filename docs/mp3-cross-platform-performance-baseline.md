# Windows / ARM64 MP3 observation checkpoint (2026-12-14)

Status: **bounded observation complete; not admission, deployment or release approval**.

The private 24-track MP3 cohort compared 12 ordinary, six long and six historically warned files on pinned Windows x86-64 and Linux aarch64 deployments. Both used the same model inputs and one inference thread. All 24 full-track pairs produced 87 genre and 56 mood/theme scores; patch counts (16,447 per platform) and warning counts matched (18 clean, six with one warning). Historical patch counts also matched. These are counts, not proof of identical decoded PCM or warning texts.

| Metric | Genre87 | MoodTheme56 |
|---|---:|---:|
| Compared values | 2088 | 1344 |
| Max absolute delta | 7.972121238708496e-7 | 4.0978193283081055e-7 |
| Mean absolute delta | 8.438757915525711e-9 | 9.707296807651542e-9 |
| Bit-identical values | 164 | 143 |

First eight Mel patches per track only: 2,359,296 compared coefficients, max absolute error 5.027651786804199e-5. No complete PCM/Mel trace. Two heads × two metrics (cosine, centered cosine) × seven nonreference Windows/Pi/mixed configurations × 24 seeds = 672 correlated queries, 2,688 top-k checks (1/5/10/20). All reported orders/overlaps identical; max rank shift zero. All tested boundaries exceeded twice the observed maximum score delta; largest observed score delta 1.7327101331510164e-6 (genre centered cosine). This does not establish a general tolerance or prove full-library/consumer ranking stability.

| Summed track timings (s) | Windows | ARM64 |
|---|---:|---:|
| Total | 106.6398765 | 1302.111904981 |
| Inference | 84.2039727 | 1285.1321536 |
| Decode | 25.7044409 | 149.596197676 |
| Features | 5.6208001 | 59.972538713 |
| Hash | 15.2968774 | 8.170426453 |
| Model load | 2.85034 | 5.752846956 |

Stage times overlap; not additive or end-to-end harness wall time. Selected cohort, not a population sample or repeated controlled throughput experiment. Inference is the primary next profiling target.

## Next work

Freeze exact producing executables/deployment manifests, model inputs, private cohort manifest and original per-platform raw observations before changes. Keep raw vectors, paths, hashes of music files and private inputs out of this public repository; no binaries/weights committed. Check archival retention independently. Compare every accepted candidate against the preceding stage AND frozen original reference; no cumulative drift by chaining compatibility.

Performance roadmap: (1) repeatable baseline harness and cold/warm runs; (2) per-model and optional operator profiling; (3) session/graph settings; (4) worker/thread budget; (5) own version-matched generic CPU/MLAS ORT build, ABI/license inventory; (6) XNNPACK and measured partition/fallback; (7) bounded batches with unchanged patch order/tail/aggregation; (8) tensor reuse; (9) dispatch audit; (10) portable representative mtune; (11) isolated LTO/PGO; (12) adaptive selection after evidence. One change at a time; measure elapsed, throughput, memory, CPU, temperature/throttling, swap, numerical/ranking regressions and impact on other services. Repeated measurements, identical inputs/settings, preserve streaming and FP32 models. No quantization or patch reduction in this track.

For every OS/architecture/ABI provide one generic release variant. No global explicit -march/-mcpu, native CPU target or ISA-raising flags; validate actual toolchain defaults and dependency compile flags. Representative mtune (or equivalent ISA-neutral tuning) is allowed, default generic as control, runtime guarded kernels with generic fallback allowed. Provisional 80% representative-system coverage goal, >=3% weighted gain and <=2% worst regression, subject to measurement noise and actual sampling; do not claim population coverage from a single Pi. No new release or nightly Rust requirement.

Defer productive cross-platform admission until optimized profiles are qualified; retain exact recipe/producing evidence and existing same-platform guard. Review both directions independently, no transitivity, no guessed tolerance. Still required: portable library binding and safe root/cleanup semantics, isolated alternating incremental scans, representative full-library consumer validation, historical admission review, license gates. No database or production policy changes authorized by this observation.
