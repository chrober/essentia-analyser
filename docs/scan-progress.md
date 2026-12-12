# Scan console progress

The `scan-features` CLI supports three presentation modes. They do not affect
the scan plan, limits, worker scheduling, model fingerprints, reanalysis
authorization, decoder policy, captured diagnostics or persisted feature data.

| Option | Interactive stderr | Redirected stderr |
|---|---|---|
| `--progress detailed` (default) | Existing per-track ANALYZED lines, complete captured warning details, errors and initialization messages | Same ordinary lines |
| `--progress status` | One refreshed compact counter line; errors remain distinct lines | Periodic plain status lines (at most one regular refresh per five seconds), errors, phase/final status |
| `--progress quiet` | Errors, migration notices, explicit dry-run candidate list | Same |

For example, append `--progress status` to an existing scan-features command.
The previous behavior remains the default. The older `scan` subcommand is
unchanged. The final stdout summary, including `--json`, is unchanged in every
mode. Exit codes and `--max-errors` are unchanged. Quiet is not silent: errors,
profile migration notices, requested candidate lists and the final summary
remain visible. Captured recoverable decoder warnings are persisted even if
their per-track messages are hidden by status or quiet.

The status line reports elapsed time, checked catalog entries, successful
analyses, selected attempts, retained results, accepted warning tracks, and
errors. "Selected" includes in-flight attempts; in dry-run it counts preview
candidates. Checked/total measures catalog traversal, not completed analyses.
There is no exact remaining-work denominator or ETA without an expensive
pre-pass, and no claim of completion when the scan stops at --max-new.
All progress originates from the coordinator, not workers. On parallel
completion waits the status can refresh elapsed time without new results;
a synchronous source stat, model initialization or single-worker analysis
can still delay refresh. A very narrow terminal may wrap a long status line.
No ANSI escapes are used for inline redraw. In legacy unguarded native mode,
the worker inherits stderr, so status uses periodic lines even on a terminal.
That legacy stderr is not filtered by progress modes. Use the existing
explicit decoder warning policy for captured diagnostics.

Manifest path validation reports a phase and periodic checked/total counters,
without changing containment checks or performing any additional file reads.
Profile/model checks and track selection have startup phase messages.
The manifest can still be slow on a NAS; reporting does not optimize it.

The mode is recorded in new analysis run metadata under console_progress.
It is intentionally not part of the feature or model fingerprint.

## Inspiration

Bliss Analyser separates logging level (`--logging trace/debug/info/warn/error`)
from an indicatif progress bar (elapsed time, bar, percent, position/length,
current message), and retains a final success/failure summary. See
https://github.com/chrober/bliss-analyser/blob/bf3bdf26b97c73cb35915a4773004cc2a53f9539/src/main.rs#L94-L106
and
https://github.com/chrober/bliss-analyser/blob/bf3bdf26b97c73cb35915a4773004cc2a53f9539/src/analyse.rs#L266-L374.
Our lazy catalog scan uses a different progress denominator; do not copy
Bliss's percentage as a claim about remaining inference work. No new Rust
dependency is introduced. A separate severity/log-file option can be considered
later; progress is deliberately independent of diagnostic collection.

## Testing

Unit tests exercise CLI defaults/validation, terminal redraw and clearing
before an error, redirected line output and throttling, and quiet suppression.
CI uses the existing locked Windows/Linux Rust and native protocol fixtures.
Real interactive PowerShell terminal rendering and large-run output parity
remain manual validation items; never switch binaries during an active scan.
