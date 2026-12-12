# Native patch streaming v1 (experimental)

## Scope and compatibility

The established EFW1 worker buffers all decoded PCM, all Mel frames and up to 2048 complete patches in Rust. At 16000 Hz, 256 samples per Mel hop, 128 frames per patch and 62 Mel frames per patch hop, the old ceiling is approximately 34 minutes of audio. Raising the ceiling alone multiplies memory per worker.

Stage 1 removes the track-length dependence of the Mel frame and transferred patch buffers while deliberately retaining the same whole-track standard MonoLoader, FrameCutter and TensorflowInputMusiCNN algorithms, settings and order. The shared C++ ring retains 128 x 96 floats (48 KiB); its wire encoding buffer is another 48 KiB. Rust consumes via a bounded two-element channel; the transport reader and consumer each own only a constant number of additional patches/temporary buffers. ONNX sessions and f64 mean/embedding accumulators are unchanged. This is **not** fully bounded-memory audio decoding: MonoLoader PCM and underlying library state can still grow with duration. Streaming native decode/resample and centered frame semantics are separate later work, requiring actual upstream parity evidence.

Activate only with the new worker and explicit guarded decoder policy:

```powershell
--audio-backend essentia --essentia-worker <verified-new-worker> --decoder-warning-policy accept --native-patch-streaming
```

Supported by analyze-features, scan-features and profile-report. Accept/reject are distinct experimental preprocessing identities, with the exact native executable/deployment hash unchanged in the fingerprint contract. The enabled recipe includes native-patch-streaming-v1. The option is off by default; EFW1 behavior and cap remain the default on both new binaries. Rebuilt native executables still have different exact hashes even in EFW1 mode. No fallback/downgrade, automatic cache migration, or implicit partial-song results. Use an isolated sidecar. The existing improvement registry's planned native-streaming-v1 rule remains unavailable: this stage is not full audio streaming or automatic improvement-specific reanalysis.

## EFW2 transport

The worker receives --stream-patches explicitly, emits EFW2 after initialization, accepts REQ2 followed by little-endian u32 path length, u32 explicit patch cap (zero means full), and UTF-8 path bytes. One request per guarded child; stdin closes after request. Output records:

| Record | Payload |
| --- | --- |
| PAT2 | Exactly 49152 bytes, little-endian f32 Mel coefficients in legacy chronological frame/band order |
| END2 | u32 actual emitted count, u64 native decode ns, u64 native feature ns |
| ERR2 | u32 error UTF-8 byte length (max 4096), bytes |

One successful terminal, matching nonzero count, stdout EOF, complete stderr capture and successful exit are all required before the result becomes eligible for normal source guard/SQLite persistence. Typed complete native errors retain diagnostic context. Malformed/truncated responses, nonfinite or negative coefficients, unexpected bytes, failures after earlier valid patches and consumer errors fail closed. No result or embedding is published from a partial response. Strict warning rejection still applies to the whole track. The bounded queue creates backpressure; on failure the receiver is dropped before killing/reaping the child and joining transport/diagnostic threads.

The 1,000,000 patch ceiling is a corruption/resource safety bound (about 11.5 days at the existing patch hop), not a supported-duration claim. With no explicit cap, crossing it is an error; an explicit positive cap retains the original meaning. Remaining frames are still validated after that cap, matching the old frontend. The configured deadline includes transfer, backpressure and incremental ONNX consumption; it is checked between patches, and cannot preempt a single blocking ONNX call. Native feature timing excludes measured pipe writes/flush, but stages overlap and cannot be summed as serial wall time. Real runtime and process-tree RSS must be measured independently.

## Verification and release gates

The fixture uses the same C++ ring header as the real worker, compares emission against direct legacy indexing, tests wrap/boundaries/caps and invalid frames after an explicit cap. Rust fixture tests exercise 2051 patches, malformed/partial/late-error streams, warning policy, timeout, receiver failure, restart and exact-profile admission. These are source-only CI with no upstream Essentia, audio or ONNX model redistribution.

Actual Essentia-linked build and genuine DSP/ONNX validation are still required. Use the existing independently pinned native toolchain, package and verify the full Windows DLL closure with scripts/package_essentia_worker_windows.py; do not overwrite the running scanner/native bundle. A real Windows native build is not supplied by the existing private Rust-only scanner workflow.

Run scripts/validate_native_patch_streaming.py with both new verified binaries, existing models, a private ordinary track and a long track with independently known full patch count greater than 2048. For synthetic 16000 Hz mono WAV, determine count from the exact PCM sample count N: frames=ceil(N/256); patches=1+floor((frames-128)/62), for frames>=128. For real compressed audio, obtain decoded count from an independently trusted reference, not from duration rounding or EFW2 itself.

The harness compares all ordinary Mel bytes, the full long-stream first 2048 patches with EFW1 capped at 2048, the complete expected EFW2 count, 143 ordinary and 143 capped-long ONNX scores, and the complete long EFW2 ONNX result for count, finite values and source identity. The long tail is not independently score-parity-validated by this test. It uses private temporary wire captures and removes them; reports are private and no production sidecar is opened. Do not execute alongside a resource-intensive ongoing scan. Compare process-tree peak memory and timings with fixed worker count and identical source/model data before claiming measured improvements. Public native artifacts, licensing approval, actual Raspberry Pi support and feature compatibility admission remain separate gates.

## Combination with container recovery

The two experimental modes are mutually exclusive. The scanner rejects a request enabling both --container-recovery and --native-patch-streaming; no combined recipe has been validated. Source inclusion is not a production-activation or semantic-compatibility decision. Genuine ONNX parity and measured memory comparison remain open before production use.
