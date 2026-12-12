# Native PCM streaming prototype (stage 2)

This branch is stacked on native patch streaming v1 (PR #17). It exposes
`essentia-worker --stream-audio` for direct, private EFW2 DSP experiments only.
The Rust scanner does not select this mode. No new analysis identity is
admitted, no production scan changes, and no existing results are relabelled.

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
Actual RAM and scheduler behavior must be measured. Native timing fields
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

The native prototype is not yet compiled against original Essentia in this
branch and does not establish bounded memory for the upstream library.
The private Windows stage-one build is independent and remains pinned to
the PR #17 source. No public binary distribution is approved.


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
