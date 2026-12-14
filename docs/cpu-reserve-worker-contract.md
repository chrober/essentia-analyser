# CPU reserve through --workers auto-N

Decision (2026-12-14): use the existing --workers option as the primary resource-budget interface. Do not introduce a separate --reserve-cpus option or a negative integer worker count. This is a design contract, not implemented behavior.

| Input | Meaning |
| --- | --- |
| positive integer | Existing exact fixed worker count |
| auto | Existing conservative automatic mode; no new affinity policy |
| auto-0 | Automatic selection within the entire inherited CPU budget, no additional explicit reserve |
| auto-N | Automatic selection with N logical CPUs of capacity reserved for other processes |

Omitted --workers retains its existing default. N is a nonnegative decimal integer, not a percent or a physical-core count. Resolve the reserve against the effective inherited CPU set and available CPU capacity, before applying existing implementation limits on worker count. Do not derive N from the globally installed CPU count, and never broaden restrictions imposed by the caller/OS. Reject malformed, overflowing, or unsatisfiable values, including a reserve leaving no capacity for analysis; do not silently clamp an explicit reserve. CPU quota and affinity are different constraints and must be reported separately. A value of auto-N is a resource budget, not a promise to start exactly capacity minus N workers. No additional fixed CPU headroom heuristic should be subtracted for explicit auto-N; conservative RAM/thermal and implementation limits still apply. Preserve the current behavior of fixed positive counts and bare auto.

## Platform contract

- Linux: determine inherited permitted logical CPU IDs, including noncontiguous sets; account for container/cpuset restrictions. For N > 0, select a subset before any ORT session or analysis worker/child creation. Apply and verify affinity, including native Essentia/FFmpeg child processes and inference threads. Normal process/thread affinity alone is not a security boundary: dependencies can change affinity; externally managed cpusets can provide a stronger boundary. Do not create privileged cgroups or alter other processes.
- Windows: analogous process affinity, taking processor groups and inherited job/process restrictions into account. Validate actual child and thread behavior. Do not truncate a >64-logical-CPU system to a single mask or silently widen its permitted set. Fail explicitly where safe enforcement is not implemented.
- macOS: reduced parallelism budget only; no supported hard exclusion of particular logical CPU IDs. Clearly report budget-only enforcement, not a reserved physical core or CPU-time quota. Consider background QoS as a separate scheduling policy. Do not claim that a QoS class pins a thread to an efficiency core.
- For unsupported or failed enforcement, distinguish a documented budget-only platform from an unexpected hard-affinity failure. Do not silently downgrade an expected hard restriction. auto-0 never expands inherited affinity.
- Topology-aware selection must account for SMT siblings and hybrid cores when information is reliably available; N still counts logical CPUs. Preserve complete physical cores where feasible, and report when a requested count cannot isolate a full core. Core choice requires evidence; no mandatory CPU 0 or assumed preference for P/E cores.

## Architecture and measurement

The analyser knows nothing about Lyrion, its process IDs, or its scheduling. The caller supplies the reserve; the analyser chooses configuration inside it. Never change affinity of Lyrion or any unrelated service. Keep priority independent of worker budget. Scope the effective limit to Rust workers, ORT thread pools (including later XNNPACK), decoder/native subprocesses and auxiliary threads. Explicit thread settings must respect the capacity policy; retain existing multi-worker/multi-thread rejection until a tested combined strategy is introduced. Parallelism budget is not an exact count of operating-system threads. On systems with only budget enforcement, simultaneous auxiliary threads may still run on any CPU.

Expose requested worker specification, inherited capacity/CPU IDs when known, requested reserve, effective analysis budget, applied CPU IDs when applicable, enforcement mode, actual workers and threads in diagnostics; show planned versus applied state on dry-run (no changes to affinity/priority in dry-run). Fail closed on invalid explicit configurations before analysis or database writes. Avoid adding Lyrion-specific flags or dependencies.

First implement and test the parser, budget calculation and platform enforcement on a separate branch, then measure fixed worker and intra-op-thread configurations within the allowed budget. Do not call the initial deterministic selection an adaptive optimizer: future measured selection can choose fewer workers, other thread allocations or batch sizes. Maintain the generic binary/ISA policy. Test inherited restricted and noncontiguous masks, reserve 0, all-but-one, invalid/overflow values, SMT/hybrid topology, child/thread inheritance and unsupported group handling, dry-run, and legacy behavior. Confirm real target enforcement on Linux and Windows; macOS requires explicit budget-only tests. Record CPU resource/temperature/RAM/throughput and numeric/ranking parity; actual service responsiveness belongs in external integration tests (e.g. latency distributions). CPU exclusion alone does not guarantee responsiveness due to shared I/O, memory, caches and thermal limits.

This stage follows the current encoder graph benchmark. Do not modify its in-flight binaries, inputs, scripts or reference measurements. No main merge or implementation in this decision commit.
