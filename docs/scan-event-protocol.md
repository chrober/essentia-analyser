# Scan progress protocol v1 and Lyrion adapter

This is the scanner-side milestone, not a deployed Lyrion settings page.
Standalone CLI behavior and feature fingerprints are unchanged. No new
analysis or reanalysis is implied by monitoring. Both sinks are opt-in.

Append to an existing scan-features invocation:

    --progress quiet --progress-events new-run.jsonl

For a local, supervising Lyrion plugin, additionally pass:

    --lms-notify-port 9000 --progress-run-id <unique-supervisor-run-id>

The file must not already exist. Prefer a private local directory outside
source/model roots. Initial file creation errors are explicit configuration
errors; subsequent write failures warn once and disable the file sink.
The file contains snapshots, not a complete audit trail; SQLite is the
authoritative persisted diagnostic and analysis history. Do not expose
private file paths in a public log. Stdout remains the final CLI summary.

Each event is a JSON object with protocol_version=1, run_id, increasing
sequence, state, phase, dry_run, elapsed_seconds, counters (null until
available), manifest_checked/manifest_total, last_completed_track and
last_completed_track_truncated. Track labels are bounded to 4096 UTF-8 bytes.
They are presentation only, not a manifest or executable argument.
Counters come from the same ScanSummary used for console rendering.
They distinguish checked catalog entries, selected attempts (including
in flight), successful writes, current/failed/unverified retained,
selection skipped, accepted warnings, failed, missing, rejected, workers
(pool capacity, not instantaneous active jobs), and limit_reached.
Dry-run selected counts candidates. Checked is traversal, not complete
feature coverage. The plugin should query its own cached counts of
published generations separately. No guessed ETA.

Phases: initializing, verifying_backend, verifying_profiles,
selecting_sources, validating_manifest, discovering_files, reconciling_tracks,
checking_missing_files, previewing, analysing, cancelling, finished.
Running snapshots are throttled to two seconds (phase transitions and
final snapshots can bypass throttling). No fake heartbeat during a
blocking synchronous source operation. Parallel completion waits can
refresh elapsed time. Terminals: completed, completed_with_errors, failed, cancelled.
Completed can be a bounded run with limit_reached=true. A failed
snapshot contains last observed counters, not a guarantee of full
accounting of in-flight work. Crashes, kills and process cancellation
may not send a terminal event. Cooperative marker-based cancellation drains active jobs before the cancelled terminal; hard kills still cannot guarantee a terminal. See scan-cancellation.md.
The supervisor must independently reap and inspect exit status.

Local JSON-RPC envelope:

    {"id":42,"method":"slim.request","params":["",["essentiaguidance","analyser","act:update","event:<serialized JSON object>"]]}

The plugin receiver must be implemented under its own dispatch namespace,
not blissmixer. It must accept only a currently admitted run, bind to
the authenticated/authorized local process context, check the exact run
ID and strictly increasing sequence, bound and validate payload size,
version, state, fields and counter types, reject stale/unknown updates,
and render untrusted track text using textContent. A run ID is correlation,
NOT an authentication secret. Return a JSON-RPC result with matching id
for accepted updates. The scanner validates the response envelope, not
a plugin-specific result field. Do not launch jobs in response to updates.
No plugin receiver is included in this PR. No changes to Guidance SPI.

Only 127.0.0.1 and a numeric port are allowed. No external URL, DNS host,
proxy or redirect. The sender uses a separate thread with one replaceable
pending snapshot, so a failed/slow Lyrion endpoint cannot delay normal
analysis. At finalization it attempts the last terminal snapshot and
joins the sender (at most an active plus a pending request, two-second
global timeout each). Delivery is best effort, not guaranteed. No
network request can authorize retry, feature replacement or process
control. Network failure produces a warning on transition to unavailable.
Because sender warnings can arrive independently, console status uses
ordinary newline snapshots when network notifications are enabled.
The JSONL sink uses synchronous writes to a caller-selected local file.

Future plugin implementation: use Proc::Background or reviewed equivalent,
explicit start/stop, single active run, bounded retry policy disabled by
default, adaptive 1s/5s browser polling, cached counts, distinct
published-vs-local coverage, diagnostic exports, and independent process
exit verification. Preserve the existing Windows-first offline mode.
Remote monitoring/management requires separate authenticated transport
and authorization; do not broaden loopback to arbitrary HTTP hosts.
No automatic rescan hook is introduced. Feature generation publication
remains explicit and outside the scan progress protocol.

Tests cover JSONL terminal snapshots, throttling, no overwrite, exact
RPC payload, bounded local loopback exchange and invalid configuration.
Actual Lyrion JSON-RPC dispatch, settings-page rendering, remote mode,
and real supervised cancellation remain integration milestones.
