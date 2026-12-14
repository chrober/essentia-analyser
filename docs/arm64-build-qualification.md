# ARM64 build qualification and Bliss build conventions

The ARM64 deployment target is generic Linux aarch64, including
piCorePlayer. No special CPU tuning for a single Raspberry Pi model.
SQLite is always accessed locally. Network music roots are independent
of native binary packaging. Existing Bliss repositories are references,
not dependencies, and are not modified by this workstream.

## Reviewed build patterns

- [bliss-mixer release workflow](https://github.com/chrober/bliss-mixer/blob/master/.github/workflows/release.yml), blob `3f275bca88a8ae30d1d6608b4664b92f749a6320`:
  Docker-based ARM GNU cross builds, explicitly migrating the historical
  Bullseye Dockerfile to Bookworm during release, separate aarch64/armhf
  binaries, SHA-256 sidecars. Its Rust toolchain is pinned to 1.97.1.
- [bliss-learner release workflow](https://github.com/chrober/bliss-learner/blob/main/.github/workflows/release.yml), blob `018f8e9cee4996ecc87c3d63f61ec21e817614b6`:
  Bullseye Docker cross builder, locked Rust dependencies, staged
  architecture-specific binaries and checksums.
- [bliss-playlist-optimizer release workflow](https://github.com/chrober/bliss-playlist-optimizer/blob/main/.github/workflows/release.yml), blob `8a059a3a3247b296830afc6dedb13a1157fc90ea`:
  verified cross-rs v0.2.5 archive, locked target build, artifact versus
  release separation.
- [bliss-analyser Cargo.toml](https://github.com/chrober/bliss-analyser/blob/master/Cargo.toml),
  blob `d7a7dcf8d24f6e66c2a3fa5f36f069587fdfe6e8`: optional FFmpeg
  static linking and Raspberry Pi audio build feature. More relevant
  to native audio dependencies than the other three Rust applications,
  but its Bliss-specific decoder configuration is not the Essentia pipeline.

Adopt the common older Debian ABI baseline, isolated Docker builder,
locked Rust dependencies, architecture naming and checksum conventions.
Bookworm is selected from the current mixer workflow rather than copying
its historical Bullseye Dockerfile. For the first qualification use the
same Rust 1.100.1 as the existing Windows diagnostic scanner, not a
toolchain downgrade to 1.97.1 merely for uniformity with Bliss projects.

## Qualification stage 1: actual ARM64 scanner and protocol fixture

A native GitHub-hosted ARM64 runner (`ubuntu-24.04-arm`) executes a
Debian Bookworm container. This combines the existing Bliss Docker/ABI
approach with actual ARM execution, instead of assuming successful
cross-compilation proves execution. The initial workflow is opt-in or
triggered by changes to its own build definition; it does not introduce
duplicate push and PR release jobs. It records the resolved image digest,
package versions, compiler and Rust identity, ELF dependencies and
required symbol versions, scanner SHA-256, locked tests and CLI smoke.
The native IPC fixture is compiled from this repository and is **not**
original Essentia. The default ort dependency must actually resolve,
link and execute on this environment; this step does not validate ONNX
model inference.

See `.github/workflows/arm64-scanner-qualification.yml` and
`docker/Dockerfile_arm64_qualification`. Base image tag and apt state
are still moving inputs in this initial capability experiment, not a
reproducible build guarantee. Pin the verified base digest and package
inputs after qualification. No binaries are uploaded from this public
workflow. Run status, not workflow existence, determines success.

## Stage 2: original native audio and runtime closure (private build)

Use the qualified generic aarch64 GNU baseline to build the actual
worker, using upstream Essentia Waf and the same reviewed upstream
revision/algorithm configuration as Windows where feasible. Record
compiler, build flags, source revision, FFmpeg/Essentia/libsamplerate/FFTW
versions and exact deployed library hashes. Prefer aligning codec
versions/configuration across platforms; Bookworm distro packages may
differ from the already pinned Windows native dependency set. Do not
silently equate them or claim that a build using older distro FFmpeg is
an equivalent deployment. If needed, build the chosen pinned codec
sources within the builder. Do not enable target-cpu=native, assume ARM
SVE/dot-product extensions, or switch the audio frontend to Bliss.
Evaluate static linking and private colocated dynamic library bundles
separately, with exact dependency and licensing evidence. Do not bundle
glibc by default or alter system libraries on a target machine.

The scanner currently verifies the full native deployment manifest only
on Windows. Before reviewed Linux analysis, design a Linux deployment
manifest/verification contract that identifies the worker and actual
ELF library closure, not just filenames or an ldd report produced on the
builder. Account for runtime resolution on the target and system ABI
requirements. Retain the existing exact worker/model identities. ONNX
Runtime's native artifacts and execution provider must also be pinned
and qualified; a successful Rust CLI build is insufficient.

Private, source-pinned development bundles only until license and
release gates are satisfied. Provide SHA-256 checksums, target ELF ABI
requirements, dependency inventory and isolated launch instructions.
No changes to the existing normal build branches or releases.

## Stage 3: target and numerical qualification

Pi target observed: piCorePlayer 11.1.0, aarch64 Linux, glibc 2.40,
Cortex-A72 and approximately 3.7 GiB RAM. Its root and temporary
filesystem are RAM-backed. Do not install a toolchain or compile there
as a prerequisite. Use an isolated local deployment directory, check
available persistent storage, dependencies and architecture, and start
with one worker/thread for a bounded diagnostic (not a hardware-specific
production default). Run synthetic and actual model/PCM tests on this
target before library updates. No ARM64 or piCorePlayer deployment has
yet been qualified by this design alone.

The cross-platform comparison and bidirectional review policy follow
[cross-platform library interoperability](cross-platform-library-interoperability.md).
No change to the same-platform admission gate, source stat checks,
schema, or source guard activation is authorized here.
