# Exact profile compatibility evidence (pre-admission)

This is the read-only paired evidence contract, not runtime compatibility admission. The [separate semantic compatibility review](semantic-compatibility-admission.md) builds on this contract.
The exact model_key remains the storage and reader gate. No schema changes,
canonical aliases, automatic migration or reanalysis.

## Workflow

Produce two fresh, isolated v3/v4 feature sidecars with the same explicit
bounded test cohort, source files, model content, original inference-label
order, threads and decoder policy, using the old and new analysis recipes.
Do not use the running full-library scan or its database as an input.
Both sides must include complete Genre87 and MoodTheme56 features, exactly
one successful producing attempt per track, complete diagnostics and
version-1 recipes. Close/checkpoint both SQLite databases.

```powershell
python scripts/compare_profile_parity_evidence.py --baseline old.db --candidate new.db --manifest tracks.txt
```

The verifier reconstructs exact keys and recipe hashes using the existing
serialization contract; checks feature model content, ordered output labels,
aggregation, source hash/stat, patches, sample rate, producing attempt/run,
scanner and native build hashes, and matching warning observations;
requires identical stored float32 bytes for all values. Different known
native build hashes and preprocessing markers are reported rather than
normalized into equivalence. Mixed recipes, unknown history, changed model
content, incomplete diagnostics, partial heads, failed attempts, and
different cohorts are rejected. The output contains aggregate counts,
head-specific drift and the exact baseline/candidate identities, manifest digest and
database hashes. Both cohorts must match the independent exact-key manifest, so shared omissions are rejected. It does not disclose track paths or audio hashes.
The tool bounds each sidecar to 256 MiB and each cohort to 512 tracks.
It opens both databases read-only and refuses SQLite companion files.
The databases must be independently closed, stable test snapshots.

EXACT_ON_COHORT means exact stored vectors for this particular successful
cohort, not proof of mathematical equivalence across all inputs.
DIFFERENT_ON_COHORT returns nonzero; structural or scope failures also
return nonzero. Coverage separates clean, warned, and long (>2048 patches,
overlapping) cases. A small or clean-only cohort is insufficient to
establish general compatibility. Source identity is compared from
durable records, not rehashed from audio by this tool. Freshness and
the original build/validation reports must be verified separately.

## Distinguish unchanged behavior from newly supported inputs

- Ordinary and accepted-warning tracks analyzed successfully in both
  modes: use the paired exact-cohort evidence above.
- Previously unanalysable container or long track: compare against an
  independent full-input reference with known patch count and full
  Mel/ONNX validation; never compare a full-song result with a truncated
  prefix and call it exact parity. The recovery record is distinct from
  an ordinary clean decode.
- An actually modified audio stream, model, label order, decoder policy,
  or feature mathematics is not automatically equivalent.

The [directional review contract](semantic-compatibility-admission.md) now
binds exact source/target keys, recipes, per-head scope, platform, evidence
digest, diagnostic classes and limitations. Evidence may be insufficient;
unreviewed same-family or transitive aliasing never authorizes reuse.
The review verifier re-extracts paired evidence from both cohort sidecars
and independently hashes the original audio. Its output is a verified review
decision, not a runtime grant. Actual producing keys and attempts are retained.

A separate shared consumer enforcement milestone is required before mixed
exact keys can be used. Existing exact-key-only consumers and scanner profile
gates remain unchanged. No actual compatibility decision for the existing
library is issued here, and targeted reanalysis remains separate.
