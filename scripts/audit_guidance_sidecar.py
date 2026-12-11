"""Private aggregate-only readiness report for a closed SQLite v3 Guidance sidecar."""
import argparse
from contextlib import closing
import json
from pathlib import Path
import sqlite3

LIMIT = 2 * 1024**3

def read_only(path):
    return sqlite3.connect(path.resolve(strict=True).as_uri() + '?mode=ro', uri=True)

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
        if s.execute('PRAGMA user_version').fetchone()[0] != 3:
            raise ValueError('SQLite v3 required')
        if s.execute('PRAGMA quick_check').fetchall() != [('ok',)]:
            raise ValueError('SQLite quick_check failed')
        keys = [x[0] for x in b.execute('SELECT File FROM TracksV2 WHERE Ignore IS NOT 1')]
        eligible = set(keys)
        if len(eligible) != len(keys) or any(not isinstance(k, str) or not k for k in keys):
            raise ValueError('ambiguous or invalid Bliss eligible keys')
        coverage = {}
        matched = {}
        for model, capability, dims in [('genre','genre',87),('moodtheme','mood_theme',56)]:
            valid_keys = set()
            fingerprints = {}
            rows = s.execute('''SELECT t.track_file,t.model_key,m.validated_against_essentia
                FROM feature_tracks t JOIN feature_models m ON m.model_key=t.model_key
                JOIN feature_track_state st ON st.track_file=t.track_file AND st.model_id=t.model_id
                WHERE t.model_id=? AND t.capability=? AND st.model_key=t.model_key
                AND typeof(t.scores_f32_le)='blob' AND length(t.scores_f32_le)=?
                AND st.file_size>0 AND length(t.audio_sha256)=64
                AND m.validated_against_essentia IN (0,1)''', (model,capability,dims*4))
            for key, fingerprint, validated in rows:
                if key not in eligible:
                    continue
                valid_keys.add(key)
                counter = fingerprints.setdefault(fingerprint, {'tracks':0,'validated_against_essentia':bool(validated)})
                counter['tracks'] += 1
            matched[model] = valid_keys
            coverage[model] = {'structurally_matched_tracks':len(valid_keys),
                               'missing_or_unmatched':len(eligible-valid_keys),
                               'fingerprints':fingerprints}
    size = sidecar.stat().st_size
    return {'schema':'essentia-guidance-sidecar-audit-v1',
            'eligible_bliss_tracks':len(eligible), 'heads':coverage,
            'both_heads_structurally_matched':len(matched['genre'] & matched['moodtheme']),
            'sidecar_bytes':size,'within_current_provider_size_limit':0<size<=LIMIT,
            'audio_bytes_verified':False,'catalog_generation_verified':False,
            'note':'Structural coverage only; not vector, current source-file, model-label, audio-byte or full scan validation.'}

if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--db', type=Path, required=True)
    p.add_argument('--bliss-db', type=Path, required=True)
    args = p.parse_args()
    print(json.dumps(audit(args.db, args.bliss_db), indent=2))
