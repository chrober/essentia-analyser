#!/usr/bin/env python3
"""Opt-in real-worker cancellation/resume test; never uses a production DB."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def events(path):
    if not path.exists():
        return []
    # Only complete JSONL records: the coordinator may currently be writing.
    raw = path.read_bytes()
    return [json.loads(line) for line in raw.split(b'\n')[:-1] if line]


def snapshot(db):
    with sqlite3.connect(db.resolve(strict=True).as_uri() + '?mode=ro', uri=True) as conn:
        require(conn.execute('PRAGMA quick_check').fetchall() == [('ok',)],
                'SQLite quick_check failed')
        rows = conn.execute('''SELECT f.track_file,f.model_id,f.model_key,
                    f.audio_sha256,f.scores_f32_le,l.attempt_id,a.outcome,
                    a.track_file,a.audio_sha256,a.file_size,a.modified_ns,
                    s.file_size,s.modified_ns,r.model_keys_json
                FROM feature_tracks f
                LEFT JOIN feature_attempt_links l
                    ON l.track_file=f.track_file AND l.model_id=f.model_id
                LEFT JOIN analysis_attempts a ON a.attempt_id=l.attempt_id
                LEFT JOIN analysis_runs r ON r.run_id=a.run_id
                LEFT JOIN feature_track_state s
                    ON s.track_file=f.track_file AND s.model_id=f.model_id
                    AND s.model_key=f.model_key''').fetchall()
        result = {}
        for track, model, key, digest, vector, attempt, outcome, producing_track, producing_hash, size, ns, state_size, state_ns, keys in rows:
            require(attempt is not None and outcome == 'success' and producing_track == track
                    and producing_hash == digest and size == state_size and ns == state_ns
                    and size is not None and ns is not None
                    and json.loads(keys).get(model) == key,
                    'Invalid producing-attempt link in test sidecar')
            require(model in ('genre', 'moodtheme') and len(vector) == (87 if model == 'genre' else 56)*4,
                    'Unexpected head or feature dimensions')
            result[(track, model)] = (key, digest, vector, attempt)
        failures = conn.execute("SELECT COUNT(*) FROM analysis_attempts WHERE outcome<>'success'").fetchone()[0]
        attempts = conn.execute("SELECT COUNT(*) FROM analysis_attempts").fetchone()[0]
        require(failures == 0, 'Unexpected failed analysis in test cohort')
        require(attempts == len({row[3] for row in result.values()}),
                'Unexpected extra or unlinked analysis attempts')
        return result


def launch(command, output, label, timeout, marker=None):
    event_file = output / (label + '.jsonl')
    stdout = output / (label + '.json')
    stderr = output / (label + '.stderr.log')
    args = command + ['--progress-events', str(event_file), '--progress-run-id', label]
    if marker is not None:
        args += ['--cancel-file', str(marker)]
    observed = None
    with stdout.open('wb') as out, stderr.open('wb') as err:
        proc = subprocess.Popen(args, stdout=out, stderr=err)
        deadline = time.monotonic() + timeout
        try:
            while proc.poll() is None:
                if marker is not None and observed is None:
                    snapshots = events(event_file)
                    if snapshots:
                        event = snapshots[-1]
                        counters = event.get('counters') or {}
                        if (event.get('state') == 'running' and event.get('phase') == 'analysing'
                                and counters.get('workers', 0) >= 2
                                and counters.get('selected', 0) > counters.get('analyzed', 0)):
                            observed = event
                            # This path is fresh and private, never a production marker.
                            marker.touch(exist_ok=False)
                if time.monotonic() >= deadline:
                    raise RuntimeError('Test deadline exceeded')
                time.sleep(0.1)
        except BaseException:
            if marker is not None and proc.poll() is None:
                marker.touch(exist_ok=True)
            # Do not force-kill native process trees. Never inspect a live DB.
            if proc.poll() is None:
                print(f'Test child PID {proc.pid} may still be running; do not reuse its directory.')
            raise
    snapshots = events(event_file)
    require(bool(snapshots), 'No complete progress events')
    require(all(b['sequence'] > a['sequence'] for a, b in zip(snapshots, snapshots[1:])),
            'Non-monotonic event sequences')
    summary = json.loads(stdout.read_text(encoding='utf-8-sig'))
    return proc.returncode, snapshots[-1], summary, observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('analyser', 'worker', 'models-dir', 'source-root', 'manifest', 'output-root'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--timeout-seconds', type=int, default=1800)
    args = parser.parse_args()
    require(args.timeout_seconds > 0, 'Positive timeout required')
    source = args.source_root.resolve(strict=True)
    models = args.models_dir.resolve(strict=True)
    output_root = args.output_root.resolve(strict=True)
    analyser = args.analyser.resolve(strict=True)
    worker = args.worker.resolve(strict=True)
    require(source.is_dir() and models.is_dir() and output_root.is_dir(), 'Invalid directories')
    require(analyser.is_file() and worker.is_file(), 'Invalid executables')
    require(not any(output_root == p or p in output_root.parents
                    for p in (source, models, analyser.parent, worker.parent)),
            'Test output must be separate from audio, models and binaries')
    tracks = args.manifest.resolve(strict=True).read_text(encoding='utf-8-sig').splitlines()
    require(12 <= len(tracks) <= 64 and len(set(tracks)) == len(tracks)
            and all(t and t == t.strip() for t in tracks),
            'Provide 12–64 distinct valid source-relative tracks, one per line')
    output = Path(tempfile.mkdtemp(prefix='essentia-cancel-test-', dir=output_root))
    print(f'Isolated test directory: {output}', flush=True)
    manifest = output / 'tracks.txt'
    manifest.write_text('\n'.join(tracks) + '\n', encoding='utf-8')
    db = output / 'features.db'
    marker = output / 'stop-request'
    command = [str(analyser), 'scan-features', '--tracks-file', str(manifest),
               '--source-root', str(source), '--db', str(db), '--models-dir', str(models),
               '--models', 'genre,moodtheme', '--audio-backend', 'essentia',
               '--essentia-worker', str(worker), '--decoder-warning-policy', 'accept',
               '--workers', '2', '--threads', '1', '--max-errors', '1',
               '--priority', 'below-normal', '--progress', 'quiet', '--json']
    code, terminal, summary, observed = launch(command, output, 'cancel', args.timeout_seconds, marker)
    require(observed is not None and marker.exists(), 'No active parallel analysis observed; test inconclusive')
    require(code != 0 and terminal['state'] == 'cancelled' and summary.get('cancelled') is True,
            'Expected explicit cancelled terminal and nonzero exit')
    selected, analyzed = summary['pending'], summary['analyzed']
    require(0 < analyzed == selected < len(tracks), 'No meaningful partial drain of admitted tracks')
    require(summary['failures'] == 0 and summary['missing_files'] == 0,
            'Unexpected failures during cancellation')
    before = snapshot(db)
    require(len(before) == 2 * analyzed, 'Cancelled run did not persist both heads for every success')
    code, terminal, summary, _ = launch(command, output, 'resume', args.timeout_seconds)
    require(code == 0 and terminal['state'] == 'completed' and not summary.get('cancelled'),
            'Resume did not complete successfully')
    require(summary['up_to_date'] == analyzed and summary['analyzed'] == len(tracks) - analyzed
            and summary['failures'] == 0 and summary['missing_files'] == 0,
            'Resume did not retain existing results and analyze only the remaining tracks')
    after = snapshot(db)
    require(len(after) == 2 * len(tracks) and {track for track, _ in after} == set(tracks),
            'Incomplete or unexpected final cohort')
    require(all(after.get(key) == value for key, value in before.items()),
            'Resume altered a previously committed feature or producing-attempt link')
    report = {'status': 'PASS', 'tracks': len(tracks), 'retained_on_resume': analyzed,
              'new_on_resume': len(tracks)-analyzed, 'observed_in_flight': True,
              'final_feature_rows': len(after), 'original_audio_modified_by_harness': False}
    (output / 'validation-report.json').write_text(json.dumps(report, indent=2)+'\n', encoding='utf-8')
    print(json.dumps(report, indent=2))


if __name__ == '__main__':
    main()
