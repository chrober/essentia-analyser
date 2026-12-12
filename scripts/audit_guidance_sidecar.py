"""Private aggregate-only readiness report for a closed SQLite v3/v4 Guidance sidecar."""
import argparse
from contextlib import closing
import json
from pathlib import Path
import sqlite3

LIMIT = 2 * 1024**3

def read_only(path):
    return sqlite3.connect(path.resolve(strict=True).as_uri() + '?mode=ro', uri=True)

def valid_relocation_chain(rows, key, fingerprint, digest, size, origin, origin_ns, current_ns):
    previous = None
    path, ns = origin, origin_ns
    if not isinstance(path, str) or not isinstance(ns, int):
        return False
    for rid, prior, old, new, model_key, audio, nbytes, before, after in rows:
        if (prior != previous or old != path or old == new or model_key != fingerprint
                or audio != digest or nbytes != size or before != ns or not isinstance(after, int)):
            return False
        previous, path, ns = rid, new, after
    return path == key and ns == current_ns


def audit(sidecar, bliss):
    sidecar = sidecar.resolve(strict=True)
    bliss = bliss.resolve(strict=True)
    if sidecar == bliss or sidecar.samefile(bliss):
        raise ValueError('sidecar must be independent of Bliss')
    for suffix in ('-wal', '-shm', '-journal'):
        if Path(str(sidecar) + suffix).exists():
            raise ValueError('SQLite companion present; close scanner and checkpoint before import')
    with closing(read_only(bliss)) as b, closing(read_only(sidecar)) as s:
        b.execute('BEGIN')
        s.execute('BEGIN')
        if s.execute('PRAGMA user_version').fetchone()[0] not in (3, 4):
            raise ValueError('SQLite v3 or v4 required')
        if s.execute('PRAGMA quick_check').fetchall() != [('ok',)]:
            raise ValueError('SQLite quick_check failed')
        keys = [x[0] for x in b.execute('SELECT File FROM TracksV2 WHERE Ignore IS NOT 1')]
        eligible = set(keys)
        if len(eligible) != len(keys) or any(not isinstance(k, str) or not k for k in keys):
            raise ValueError('ambiguous or invalid Bliss eligible keys')
        history_tables = {'analysis_runs', 'analysis_attempts', 'feature_attempt_links'}
        tables = {row[0] for row in s.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        present = tables & history_tables
        history_available = present == history_tables
        relocations = {}
        if 'feature_identity_reconciliations' in tables:
            for attempt, head, *event in s.execute('''SELECT producing_attempt_id,model_id,reconciliation_id,previous_id,
                from_track,to_track,model_key,audio_sha256,file_size,from_modified_ns,to_modified_ns
                FROM feature_identity_reconciliations ORDER BY reconciliation_id'''):
                relocations.setdefault((attempt,head), []).append(event)
        coverage = {}
        matched = {}
        linked = {}
        for model, capability, dims in [('genre','genre',87),('moodtheme','mood_theme',56)]:
            valid_keys = set()
            fingerprints = {}
            linked_keys = set()
            columns = ',r.model_keys_json,a.attempt_id,a.track_file,a.modified_ns,st.modified_ns,t.audio_sha256,st.file_size' if history_available else ',NULL,NULL,NULL,NULL,NULL,NULL,NULL'
            joins = '''LEFT JOIN feature_attempt_links l ON l.track_file=t.track_file AND l.model_id=t.model_id
                LEFT JOIN analysis_attempts a ON a.attempt_id=l.attempt_id
                    AND a.outcome='success' AND a.audio_sha256=t.audio_sha256
                    AND a.file_size=st.file_size
                LEFT JOIN analysis_runs r ON r.run_id=a.run_id''' if history_available else ''
            rows = s.execute('''SELECT t.track_file,t.model_key,m.validated_against_essentia''' + columns + '''
                FROM feature_tracks t JOIN feature_models m ON m.model_key=t.model_key
                JOIN feature_track_state st ON st.track_file=t.track_file AND st.model_id=t.model_id
                ''' + joins + '''
                WHERE t.model_id=? AND t.capability=? AND st.model_key=t.model_key
                AND typeof(t.scores_f32_le)='blob' AND length(t.scores_f32_le)=?
                AND st.file_size>0 AND length(t.audio_sha256)=64
                AND m.validated_against_essentia IN (0,1)''', (model,capability,dims*4))
            reconciled_keys = set()
            for key, fingerprint, validated, model_keys_json, attempt, origin, origin_ns, current_ns, digest, size in rows:
                if key not in eligible:
                    continue
                valid_keys.add(key)
                if model_keys_json is not None:
                    try:
                        model_keys = json.loads(model_keys_json)
                    except (TypeError, ValueError):
                        model_keys = None
                    chain = relocations.get((attempt,model), [])
                    if (isinstance(model_keys, dict) and model_keys.get(model) == fingerprint
                            and valid_relocation_chain(chain,key,fingerprint,digest,size,origin,origin_ns,current_ns)):
                        linked_keys.add(key)
                        if chain:
                            reconciled_keys.add(key)
                counter = fingerprints.setdefault(fingerprint, {'tracks':0,'validated_against_essentia':bool(validated)})
                counter['tracks'] += 1
            matched[model] = valid_keys
            linked[model] = linked_keys
            coverage[model] = {'structurally_matched_tracks':len(valid_keys),
                               'missing_or_unmatched':len(eligible-valid_keys),
                               'fingerprints':fingerprints,
                               'matching_producing_attempt_tracks':len(linked_keys),
                               'reconciled_producing_attempt_tracks':len(reconciled_keys),
                               'unknown_or_unmatched_provenance_tracks':len(valid_keys-linked_keys)}
    size = sidecar.stat().st_size
    return {'schema':'essentia-guidance-sidecar-audit-v2',
            'analysis_history_available':history_available,
            'analysis_history_tables_present':sorted(present),
            'eligible_bliss_tracks':len(eligible), 'heads':coverage,
            'both_heads_structurally_matched':len(matched['genre'] & matched['moodtheme']),
            'both_heads_matching_producing_attempt':len(linked['genre'] & linked['moodtheme']),
            'sidecar_bytes':size,'within_current_provider_size_limit':0<size<=LIMIT,
            'audio_bytes_verified':False,'catalog_generation_verified':False,
            'note':'Structural coverage and matching stored producing-attempt links only; not vector, current source-file, model-label, audio-byte or full scan validation. Unknown provenance is not a clean observation.'}

if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--db', type=Path, required=True)
    p.add_argument('--bliss-db', type=Path, required=True)
    args = p.parse_args()
    print(json.dumps(audit(args.db, args.bliss_db), indent=2))
