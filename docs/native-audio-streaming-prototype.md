# Native PCM streaming prototype (stage 2)

This stage builds on native patch streaming v1 (merged PR #17). It exposes `essentia-worker --stream-audio` and the explicit experimental
scanner option `--native-pcm-streaming`. Existing defaults and exact stored
keys are unchanged. No cross-profile admission, production activation or
relabeling of existing results.

## Pinned upstream evidence

The source reviewed is original MTG Essentia commit
`b0661db99be4a8e2c6fabbe90a996f89786fdd8e`.

- [MonoLoader](https://github.com/MTG/essentia/blob/b0661db99be4a8e2c6fabbe90a996f89786fdd8e/src/algorithms/io/monoloader.cpp):
  standard MonoLoader runs an inner streaming MonoLoader connected to a
  collecting VectorOutput. The streaming implementation already combines
  original AudioLoader, MonoMixer and Resample. Preserve the existing
  parameters (16000 Hz, mix, quality 4, default audioStream 0), not a new
  FFmpeg command or an independently chunked resampler.
- [FrameCutter](https://github.com/MTG/essentia/blob/b0661db99be4a8e2c6fabbe90a996f89786fdd8e/src/algorithms/standard/framecutter.cpp):
  use original streaming FrameCutter with 512 samples, hop 256, zero-centered,
  threshold 0, and explicitly silentFrames=keep. The streaming default adds
  noise to silent frames; this would not reproduce the standard frontend.
  Both implementations may emit an additional trailing frame. The existing
  application requires exactly ceil(decoded_sample_count / 256) frames,
  and only complete 128-frame patches at hop 62.
- [SourceProxy](https://github.com/MTG/essentia/blob/b0661db99be4a8e2c6fabbe90a996f89786fdd8e/src/essentia/streaming/sourceproxy.h)
  forwards totalProduced to the actual underlying source. The upstream
  counters and FrameCutter positions are signed int. Do not equate the
  EFW2 protocol ceiling with supported native duration.

## Prototype topology

Original streaming MonoLoader -> original streaming FrameCutter -> bounded
frame consumer -> original standard TensorflowInputMusiCNN -> existing
Mel ring -> EFW2 PAT2/END2/ERR2. No full PCM vector, no duplicate FFT or filter
bank. The consumer keeps one last frame pending until the decoded sample
count is known. After the scheduler has drained all tokens, admit the last
frame only if it belongs to the legacy frame count; drop at most one
additional trailing frame. Any other count mismatch fails, and no END2
success is emitted. Short signals and invalid Mel values remain errors.
One request uses fresh algorithms and an explicitly non-owning scheduler;
C++ scope owns the algorithms. Decoder/transport errors are not converted
to success.

The prototype conservatively bounds decoded sample counts using the original
source sample rate, a one-billion-token margin in both rate domains and
the EFW2 safety ceiling. It checks the source count after each scheduler
step; this is a guard, not a proof of every upstream internal counter or
buffer bound. Reject unsupported source rates; do not silently truncate.
Synthetic native memory measurements are recorded below; real scanner process-tree behavior remains unmeasured. Native timing fields
are overlapping stage estimates (scheduler residual and Mel callback time
minus pipe writes), not directly comparable isolated decode timings.

## Acceptance gates

1. First prove and preserve PR #17 stage-one genuine linked native build.
2. Build the prototype against exactly the pinned upstream and observed
   dependency versions. The existing fixture-only CI cannot validate it.
3. Run scripts/test_native_audio_streaming_dsp.py with the genuine worker,
   a trusted FFmpeg executable and a private report path. Require exact full
   EFW2 Mel-byte parity with the buffered EFW2 mode for frame/patch boundaries,
   silence, asymmetric stereo, resampling, FLAC, MP3 and the full tail of
   a recording above 2048 patches. The expected count for 16 kHz PCM is
   independently calculated. Include explicit cap tests. No model weights
   or library audio are necessary.
4. Only then add a separate explicit scanner option/profile/recipe,
   preserve strict/accept decoder guard behavior, verify real ONNX heads and
   source/SQLite provenance, and benchmark peak process-tree memory vs EFW2
   buffered PCM on identical sources/settings. Require multi-codec and
   real long-track parity; do not infer general compatibility from a
   handful of synthetic fixtures.

Gates 1–3 passed in the private Windows validation on 2026-12-12, as documented below. Source inclusion of the native prototype and explicit experimental scanner option is permitted; gate 4 remains required for productive use. The measurements do not prove bounded memory for every upstream input. No public binary distribution is approved.


## Controlled Windows native memory measurement

Use `scripts/benchmark_native_pcm_streaming_windows.py --worker <verified-worker> --report <private-report.json>`.
Default durations are 5, 20 and 40 minutes of deterministic 16 kHz mono
PCM; three fresh processes per mode/duration, alternating buffered/streaming
order. Identical worker binary, input, patch transport, full patch count
and exact Mel digest are required for every trial. This measures the PCM
stage separately from the already changed Mel ring and Rust aggregation.
The harness reads Windows PSAPI peak working-set and peak pagefile/commit
counters during process lifetime every 25 ms and retains the largest
successfully observed kernel peaks. It aborts on inadequate samples,
timeout, invalid terminal or numerical mismatch. Median values, raw
trials, wall time and observed bytes/minute growth are reported.

This is a native-only microbenchmark, not a scanner process-tree benchmark,
nor a promise of constant upstream memory. Peak counters sampled before
exit are lower bounds; elapsed times include wire output to local disk,
not ONNX inference. File-cache effects, allocator variation, and other
runner activity can affect timings. Do not equate private commit with
resident RAM. No arbitrary hardware-specific numerical pass threshold is
used. Review the duration slope and variance, then verify the entire
scanner plus native child under fixed concurrent workloads before
claiming production resource improvements. No private audio or ONNX model
downloads are needed for these synthetic measurements.


## Verified Windows results — 2026-12-12

Private [validation run 48987315157](https://github.com/chrober/essentia-analyser-private-build/actions/runs/48987315157), job 150673670345, completed successfully. Source pin
`642ea212362ef19525eb1483bf58425d3f2ea1e1`; native worker SHA-256
`4d3195714020e92d92f34faa57d4401b3451831d743c5c4c5ed31127a456cca0`.
The original upstream Essentia Waf cache was restored using the exact
observed native dependency key. The closed DLL bundle, legacy native
smoke test, stage-one DSP gate, full-tail PCM parity and memory benchmark
all passed. The report artifact (private, seven-day retention) is
`native-audio-streaming-validation-reports`, ID 16622248297,
archive SHA-256 `dcd391ebc5d313fcc9c6db6240dd980731aebf7d190c6748b1131e4557256342`.
The following durable summary is transcribed from the successful job log.

All 12 stage-two synthetic parity cases passed: six frame/patch boundary
cases, silence, stereo/resampling, explicit cap, FLAC, MP3 and the full
2051-patch long tail. All 18 memory trials passed exact full-patch digest
and count validation.

### Median measurements (bytes, seconds)

| Minutes | Patches | Mode | Peak working set | Peak commit | Wall seconds |
| ---: | ---: | --- | ---: | ---: | ---: |
| 5 | 301 | Buffered | 67395584 | 79581184 | 0.235 |
| 5 | 301 | Streaming | 38363136 | 30568448 | 0.235 |
| 20 | 1208 | Buffered | 168767488 | 231636992 | 0.719 |
| 20 | 1208 | Streaming | 51597312 | 34934784 | 0.765 |
| 40 | 2418 | Buffered | 304910336 | 436068352 | 1.125 |
| 40 | 2418 | Streaming | 51974144 | 35991552 | 1.203 |

At 40 minutes the observed working-set reduction is 82.95%, and peak
commit reduction 91.75%. Between 5 and 40 minutes the observed working-set
growth is approximately 6.47 MiB/min buffered versus 0.37 MiB/min streaming.
The 20-to-40-minute streaming working-set medians differ by only 376832 bytes.
The 40-minute median wall time increases by approximately 6.9%. These
results support the native architecture, but are specific to one Windows
runner, synthetic 16 kHz mono WAV, local disk output and observed kernel
high-water counters. They are not a full scanner throughput claim,
a general constant-memory guarantee, nor a feature compatibility admission.

No ONNX models were executed. Real music, decoder-warning behavior in the
new scanner-selected mode, the complete producing-attempt contract, full
scanner process-tree memory and Raspberry Pi remain unvalidated.
The new scanner option is experimental and off by default. Its real full-song ONNX parity and complete process-tree resource validation are outstanding. No production binary release or deployment.


## Explicit experimental scanner activation

Use `--native-pcm-streaming --audio-backend essentia --essentia-worker <verified-worker> --decoder-warning-policy accept` with analyze-features, scan-features or profile-report. The worker must support --stream-audio; there is no fallback to another mode. Both decoder policies are supported with distinct exact preprocessing identities. PCM streaming is mutually exclusive with --native-patch-streaming and --container-recovery. The guarded EFW2 transport, bounded queue, per-track inference accumulation, deadline, complete diagnostic capture, terminal count, EOF and exit verification are reused without changing the native DSP implementation. The full audio source guard and transactional producing-attempt links apply to scans. Standalone analyze-features is a read-only probe in this mode; persistence requires scan-features. Run provenance records native-pcm-streaming-v1 in the analysis recipe. Existing exact-key profile gate remains in force. No automatic reanalysis or migration.

Run the new private full-song ONNX/SQLite gate **after the full-library scan completes**:

```powershell
python scripts/validate_native_pcm_streaming.py `
  --analyser <verified-analyser.exe> --worker <verified-worker.exe> `
  --models-dir <models> --source-root <source-root> `
  --manifest <exact-relative-track-list.txt> `
  --long-key <exact-long-track-key> --expected-long-patches <independent-count> `
  --output-root <private-existing-directory>
```

Use 2–32 known playable tracks, including one ordinary control and a track
with independently determined full patch count above 2048. Use forward-slash
portable relative keys. Optional --registry and --workers N (bounded by cohort and scanner CPU capacity); default 1,
one inference thread, identical settings and same worker/analyser binary in
both scans. The harness independently hashes sources before and after each
scan; it creates two fresh sidecars, first buffered EFW2 then PCM EFW2.
The existing compatibility-evidence verifier checks exact keys, complete
linked provenance, complete decoder diagnostics and byte equality of
both stored heads on the complete independently specified cohort.
Full long-track results, not just prefixes, are compared. The report
must show the independent full patch count in both modes and distinct
expected producing improvement recipes. The report remains evidence
only, no admission. The default parity run does not measure process-tree RAM. The optional benchmark below does. Recovered inputs and real native strict-warning failures remain separate activation checks.
The private output directory contains logs and source identities; share
only the aggregate validation-report.json. No production DB is opened.


## Optional full-scanner resource benchmark

Use the same validated scanner/worker, models, registry and manifest; no new
scanner binary is needed. The external development tool requires psutil
(tested with 7.2.2); the analyser itself and the default ONNX parity gate
have no new dependency. Install in a separate Python environment if needed:

```powershell
python -m venv <private-venv>
& <private-venv>/Scripts/python.exe -m pip install psutil==7.2.2
```

Append `--benchmark-repeats 2 --sample-interval-ms 100 --workers 2` to the
validation invocation above and use that Python executable. This runs four
fresh isolated scans, alternating patch/PCM order. Three repetitions are
also supported. Choose worker count appropriate to the host and a cohort
large enough for actual overlap; use a mix of ordinary and independently
counted long tracks. The same worker count, one ONNX thread per worker,
exact model inputs, source bytes and full output vectors must be preserved
between all trials. Every repeat must pass the full-cohort comparison and
cross-repeat exact vector comparisons. The report retains individual trial
values, medians, sample quality and observed concurrency; insufficient
complete native-child samples fails the benchmark rather than silently
claiming a zero-memory worker. The preflight rejects known active scanner
and worker process names; this is a precaution, not an exclusive system
lock. Run only after the production library scan has ended.

External sampling is independent of track completions and covers the
single-worker and multi-worker paths, including model initialization.
For each observation, enumerate the scanner and its descendants, read
their current resident memory and (Windows only) private bytes, then
recheck process membership/identity. Discard incomplete snapshots.
The aggregate peaks are maxima of the sampled sums, not the sum of
independent per-process peaks. Shared mappings can be counted more than
once; the counters are non-atomic and sampling can miss transient peaks.
Private bytes are not resident physical memory. The actual interval can
be longer than requested; the report records the maximum sampling gap.
Elapsed time is measured after process launch until observed exit;
scanner-reported elapsed time is separate. If the sampler observes fewer
concurrent descendants than requested workers, do not claim a fully
concurrent benchmark. OS scheduling, file caching and measurement
overhead remain confounders. No throughput/constant-RAM guarantee or
automatic performance threshold is inferred.

A timeout or measurement error requests cooperative cancellation of the
isolated test only; verify process exit before reading the sidecar or
starting another trial. Previously observed descendants must be gone
before accepting a measured success. This is observation, not a proof of
all possible descendant lifetimes. No unrelated process is terminated.
The aggregate report contains no track paths, audio hashes or PIDs. Test
directories, raw logs and sidecars remain private. Synthetic subprocess
tests qualify the measurement code on Linux and Windows; they do not
establish actual ONNX performance. Actual production-model resource
results remain outstanding until this benchmark is run.
