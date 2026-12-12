# Experimental container recovery v1

The initial rule handles a specific, structurally proven class: an ID3v2.3/v2.4 tag (no extended flags/footer) immediately followed by a complete RIFF/WAVE container whose format is MPEG Layer III (0x0055). It is based on a privately investigated real library file; no copyrighted audio or private paths are committed. The source had an ID3 prefix of 2126 bytes and a RIFF container of 3153842 bytes, with fmt/fact/data chunks. Earlier manual analysis of the RIFF and raw MP3 payload produced 198 patches and exactly equal 143 Genre/Mood scores. This is motivation, not validation of the new code.

## Admission and execution

* Explicit `--container-recovery` on analyze-features, scan-features or profile-report, only with `--audio-backend essentia --decoder-warning-policy accept`. Default, unguarded and reject behavior do not enable recovery.
* Run the original native decoder first. Retry only on a complete, typed EFW1 status-1 response with exact `AudioLoader: Could not open file ` prefix, no trailing stdout, successful child exit, and complete diagnostic capture. No fallback on transport, protocol, timeout, nonzero child exit, other decoder errors, warnings alone or successful decode.
* Parse the exact synchsafe tag boundary, bounded RIFF length ending at EOF, bounded chunks with padding, single MPEG Layer III fmt and data chunks, and an initial plausible Layer III header. Reject unknown layout, duplicates, malformed sizes, flags, non-MP3 WAVE or arbitrary signature searches. No scanning through unrelated bytes or repair of MPEG frames.
* Copy exactly the RIFF range in bounded 64 KiB buffers to a fresh temporary directory and recovered.wav; never modify the original source or re-encode. Limits: 16 MiB tag, 512 MiB RIFF, 4096 chunks. tempfile is already pinned in Cargo.lock as a transitive package; explicitly require it for RAII cleanup. Directory cleanup is best effort on abrupt termination; use a trusted local temp environment.
* One new guarded native process, same worker binary and DSP, same requested patch cap; no recursive fallback. Each native attempt has its configured timeout, so the complete recovery may take up to two native deadlines plus I/O and inference. Successful retry diagnostics describe that decode; the first failure is retained in recovery evidence. Timing total includes first attempt and extraction; native stage timings describe the successful attempt.
* Original source hash/stat/key remain authoritative. Existing source guard wraps the complete operation for scan and recovery probes. SQLite producing-attempt diagnostics_json contains recovery.improvement_id, method, source_offset, extracted_bytes, extracted_sha256 and original_decoder_error. The extracted hash is not substituted for the original audio hash. No native binary or IPC version change.

## Compatibility and reanalysis

The opt-in profile has a distinct exact preprocessing identity, including for normally decoded tracks. Without the flag existing fingerprints remain unchanged. The recipe records the enabled improvement, while the actual producing attempt records recovery only when it was used. A clean successful retry does NOT establish a clean original decode. Do not mix the experimental profile with existing library features or weaken consumer exact-key checks.

Use a separate test sidecar for scan-features. Standalone analyze-features with this flag does not permit --db; persisted recovery must use scan-features so there is a producing-attempt link and run recipe. Existing migration gates still apply. The planned improvement-report rule remains unavailable for automatic execution: selective --reanalyse improved, profile compatibility admission and retry tracking are later milestones. No existing results are relabelled; no automatic reanalysis or active production scan changes.

For read-only inspection of successful recoveries in a test sidecar:
```sql
SELECT a.track_file,a.audio_sha256,json_extract(a.diagnostics_json,'$.recovery')
FROM analysis_attempts a
WHERE a.outcome='success' AND json_extract(a.diagnostics_json,'$.recovery.improvement_id')='container-recovery-v1';
```
Raw diagnostics and source paths are private.

## Validation

Synthetic byte-only parser tests and native IPC fixture tests cover exact extraction/cleanup, rejected layouts, completed open failure, trailing stdout, abnormal exit, unrelated error, disabled mode, normal success and original preservation. Transaction tests cover producing-attempt evidence and unchanged source identity. These are not actual Essentia/ONNX execution.

Run the private real validation harness after the ongoing full-library scan or on independent resources. Use a CI-verified analyser build, the verified original worker/models, the privately available failing track and a known ordinary control track. No production DB is used.

```powershell
python scripts/validate_container_recovery.py `
  --analyser 'C:\Tools\Essentia\essentia-analyser.exe' `
  --worker 'C:\Tools\Essentia\essentia-worker.exe' `
  --models-dir 'C:\Tools\Essentia\models' `
  --source 'C:\Private\failed.mp3' `
  --ordinary-track 'C:\Private\ordinary.mp3' `
  --output-root 'C:\Data\Essentia-tests'
```

The harness reproduces the original failure, compares all 143 scores and patch count with an independent byte-sliced RIFF reference, checks ordinary-track parity, verifies both original source hashes and the distinct profile keys. Reports/logs are private; the temporary RIFF reference is removed. Native timeout or subprocess failure is not a pass. Inspect any remaining test processes after an external timeout. One case plus one control cannot authorize general equivalence across profiles. Keep this PR experimental pending real parity and current CI; no public native/model distribution.
