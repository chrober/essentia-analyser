# Cooperative cancellation (local process supervision)

Append --cancel-file <fresh-private-path> to scan-features. The marker must
not exist at startup and its parent must exist. Use a unique per-run path
in a private local supervisor-owned directory outside source, models and
database paths. Do not reuse stale markers. The scanner does not create,
read contents of, or delete this path. The supervising process requests a
stop by creating the marker (an empty file suffices). The request latches.

The coordinator checks the marker during manifest validation, between
preparation phases, before track admission, and on parallel result waits.
When detected, stop admitting new jobs, close the task sender and drain
all in-flight results through the normal transactional writer. The worker
sessions are dropped on scope exit. A marker is not a request to interrupt
ONNX or kill a native child. A blocking filesystem operation, single-track
analysis, or stuck underlying inference can delay the stop; the existing
native timeouts still apply. No guaranteed maximum cancellation latency.

Progress phase cancelling and terminal cancelled are separate from failure
and normal completion. Completed scan summary includes cancelled=true
and retained counters; exit is nonzero (the existing Result error path).
Cancellation before a summary is initialized sends the cancelled terminal
but has no stdout summary. Error counts remain actual observed errors.
Failure threshold and other fatal errors remain distinct, except when
cooperative cancellation is already being drained. Hard process kills,
signals and power loss are not covered. The future plugin must independently
reap/verify the child; a terminal notification is not process death.

No automatic cancellation or reanalysis is enabled. No changes to feature
keys, decoder behaviour, schema, native executable or current analysis.
A supervisor must own the marker directory, serialize start/stop requests,
and clean up only after reaping the intended child. Browser callers must
not supply arbitrary paths or process IDs. Do not use a shared world-writable
directory. Remote management and actual Lyrion dispatch remain separate.

Tests cover marker admission/latching and draining two already-admitted
synthetic completions through the actual SQLite writer with intact attempt
links. This does not execute ONNX. Full native/ONNX cancellation and actual
process-tree lifecycle need Windows/Linux integration testing.

## Real native/ONNX cancellation and resume gate

Run `scripts/validate_native_cancellation.py` with an independently verified analyser build containing cooperative cancellation, matching native worker/models, a readable source root and a private manifest of 12–64 distinct, known playable tracks (exact source-relative keys). Provide an existing local output directory outside audio/model/binary directories. The harness creates a new unique test directory and sidecar, observes an in-flight parallel analysis via JSONL, requests cooperative stop, reaps the child, then resumes the same bounded cohort. It checks terminal events, SQLite integrity, exact producing-attempt links, complete heads and unchanged feature bytes/attempt IDs for retained tracks. It neither touches an existing scan DB nor modifies source files. A too-fast cohort without observed active work is inconclusive, not a pass. Do not start it alongside a resource-intensive production scan. A timeout does not force-kill native process trees; inspect the reported test PID before reusing the environment.

Example (replace paths with verified local paths):

```powershell
python scripts/validate_native_cancellation.py `
    --analyser 'C:\Tools\Essentia\essentia-analyser.exe' `
    --worker 'C:\Tools\Essentia\essentia-worker.exe' `
    --models-dir 'C:\Tools\Essentia\models' `
    --source-root '\\NAS\music' `
    --manifest 'C:\Data\test-tracks.txt' `
    --output-root 'C:\Data\Essentia-tests'
```

A successful run writes `validation-report.json` in the unique test directory. Keep raw manifests, events, stderr and databases private. No real native/ONNX execution is claimed by this commit; the local run remains a production-activation gate; source inclusion does not establish real native lifecycle validation.
