#!/usr/bin/env python3
"""Read-only, bounded exact-parity evidence for two isolated schema-v3/v4 cohorts.

No profile admission, no key aliasing, no migration, no library access.
"""
import argparse
from contextlib import closing
import hashlib
import json
import math
from pathlib import Path
import re
import sqlite3
import struct

HEADS = {'genre': ('genre', 87), 'moodtheme': ('mood_theme', 56)}
NATIVE_HASHES = {'essentia_cpp_worker_binary_sha256',
                 'essentia_cpp_native_deployment_manifest_sha256'}
PIPELINE = 'effnet-mean-patch-classification-v1'
MAX_TRACKS = 512
MAX_DB_BYTES = 256 * 1024 * 1024


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, sort_keys=True,
                                     separators=(',', ':'), allow_nan=False).encode()).hexdigest()


def valid_hash(value):
    return isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value) is not None


def file_hash(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(65536), b''):
            h.update(chunk)
    return h.hexdigest()


def closed_db(path):
    path = path.resolve(strict=True)
    require(path.is_file() and 0 < path.stat().st_size <= MAX_DB_BYTES,
            'Use a bounded isolated cohort sidecar, not the library DB')
    for suffix in ('-wal', '-shm', '-journal'):
        require(not Path(str(path)+suffix).exists(), 'Close/checkpoint cohort before comparison')
    return path


def model_record(row):
    embedding, classifier, hashes, preprocessing, aggregation, labels, validated = row
    hashes, labels = json.loads(hashes), json.loads(labels)
    require(isinstance(hashes, dict) and all(valid_hash(v) for v in hashes.values())
            and embedding in hashes and classifier in hashes, 'Invalid model hashes')
    require(isinstance(labels, list) and all(isinstance(s, str) and s for s in labels)
            and labels == sorted(set(labels)), 'Invalid stored label order')
    require(validated in (0, 1), 'Invalid validation marker')
    exact = digest([embedding, classifier, hashes, preprocessing, aggregation, labels, bool(validated)])
    return exact, dict(embedding=embedding, classifier=classifier, hashes=hashes,
                       preprocessing=preprocessing, aggregation=aggregation,
                       labels=labels, validated=bool(validated))


def extract(path):
    path = closed_db(path)
    before = file_hash(path)
    with closing(sqlite3.connect(path.as_uri()+'?mode=ro', uri=True)) as conn:
        conn.execute('PRAGMA query_only=ON')
        conn.execute('BEGIN')
        require(conn.execute('PRAGMA user_version').fetchone()[0] in (3, 4), 'Schema v3 or v4 required')
        require(conn.execute('PRAGMA quick_check').fetchall() == [('ok',)], 'Invalid SQLite database')
        require(conn.execute('PRAGMA foreign_key_check').fetchone() is None, 'Foreign key violation')
        n = conn.execute('SELECT COUNT(*) FROM feature_tracks').fetchone()[0]
        require(0 < n <= MAX_TRACKS * len(HEADS), 'Invalid cohort size')
        rows = conn.execute('''SELECT t.track_file,t.model_id,t.capability,t.model_key,t.audio_sha256,
                t.scores_f32_le,t.patches_analyzed,
                m.embedding_model,m.classification_model,m.models_sha256_json,
                m.preprocessing_version,m.aggregation,m.classes_json,m.validated_against_essentia,
                s.model_key,s.file_size,s.modified_ns,
                a.attempt_id,a.track_file,a.outcome,a.audio_sha256,a.file_size,a.modified_ns,
                a.patches_analyzed,a.sample_rate,a.diagnostics_json,
                r.model_keys_json,r.settings_json,r.executable_sha256
            FROM feature_tracks t
            LEFT JOIN feature_models m ON m.model_key=t.model_key
            LEFT JOIN feature_track_state s ON s.track_file=t.track_file AND s.model_id=t.model_id
            LEFT JOIN feature_attempt_links l ON l.track_file=t.track_file AND l.model_id=t.model_id
            LEFT JOIN analysis_attempts a ON a.attempt_id=l.attempt_id
            LEFT JOIN analysis_runs r ON r.run_id=a.run_id
            ORDER BY t.track_file,t.model_id''')
        profiles, tracks, identity = {}, {}, None
        for row in rows:
            (track, head, capability, key, audio, vector, patches) = row[:7]
            require(isinstance(track, str) and track and head in HEADS, 'Unexpected track/head')
            cap, dims = HEADS[head]
            require(capability == cap and isinstance(vector, bytes) and len(vector)==dims*4,
                    'Invalid feature dimensions/capability')
            values = struct.unpack('<'+'f'*dims, vector)
            require(all(math.isfinite(v) and 0<=v<=1 for v in values), 'Invalid score')
            require(valid_hash(audio) and isinstance(patches,int) and patches>0, 'Invalid source/patch identity')
            exact, model = model_record(row[7:14])
            require(key==exact and len(model['labels'])==dims, 'Stored exact model key mismatch')
            require(row[14]==key and isinstance(row[15],int) and row[15]>0
                    and isinstance(row[16],int), 'Missing source snapshot')
            require(row[17] is not None and row[18]==track and row[19]=='success'
                    and row[20]==audio and row[21:23]==row[15:17]
                    and row[23]==patches and row[24]==16000, 'Invalid producing attempt')
            diagnostics = json.loads(row[25])
            require(isinstance(diagnostics,dict) and diagnostics.get('policy') in ('accept','reject'),
                    'Explicit guarded diagnostics required')
            warnings, stderr = diagnostics.get('warning_count'), diagnostics.get('stderr_lines')
            require(type(warnings) is int and type(stderr) is int and 0<=warnings<=stderr,
                    'Invalid warning counters')
            require(diagnostics['policy']!='reject' or warnings==0, 'Rejected warnings in successful result')
            for field, count in [('warning_messages',warnings),('other_stderr_messages',stderr-warnings)]:
                messages=diagnostics.get(field)
                require(isinstance(messages,list) and len(messages)==count
                        and all(isinstance(v,str) for v in messages),
                        'Incomplete diagnostic message capture')
            require(not diagnostics.get('recovery'), 'Recovered audio requires separate evidence, not parity')
            keys, settings = json.loads(row[26]), json.loads(row[27])
            require(set(keys)==set(HEADS) and keys.get(head)==key, 'Producing run keys mismatch')
            require(valid_hash(row[28]), 'Unknown producing scanner executable')
            recipe = settings.get('analysis_recipe') or {}
            order = recipe.get('inference_label_order') or {}
            threads = recipe.get('effective_threads')
            improvements = recipe.get('enabled_improvements')
            require(recipe.get('recipe_version')==1 and recipe.get('pipeline_revision')==PIPELINE
                    and recipe.get('exact_model_keys')==keys and set(order)==set(HEADS)
                    and isinstance(order[head],list) and sorted(order[head])==model['labels']
                    and type(threads) is int and threads>0 and isinstance(improvements,list)
                    and all(isinstance(v,str) for v in improvements)
                    and len(improvements)==len(set(improvements)), 'Missing/invalid original recipe')
            recipe_key = digest([1,PIPELINE,keys,order,threads,improvements])
            require(recipe.get('recipe_key')==recipe_key, 'Producing recipe digest mismatch')
            require(settings.get('decoder_warning_policy')==diagnostics['policy']
                    and settings.get('preprocessing_version')==model['preprocessing']
                    and settings.get('threads')==threads, 'Producing run settings mismatch')
            for field, hashed_name in [('native_worker_sha256','essentia_cpp_worker_binary_sha256'),
                                       ('native_deployment_sha256','essentia_cpp_native_deployment_manifest_sha256')]:
                require(settings.get(field)==model['hashes'].get(hashed_name), 'Native build hash mismatch')
            require(valid_hash(settings.get('native_worker_sha256')), 'Native worker identity required')
            run = dict(executable_sha256=row[28], recipe_key=recipe_key, keys=keys, label_order=order,
                       threads=threads, improvements=improvements, decoder_policy=diagnostics['policy'],
                       os=settings.get('os'), arch=settings.get('arch'))
            require(run['os'] and run['arch'], 'Unknown producing platform')
            require(identity is None or identity==run, 'Cohort mixes producing recipes/builds/platforms')
            identity=run
            require(head not in profiles or profiles[head]==model, 'Mixed head profile')
            profiles[head]=model
            track_record=tracks.setdefault(track,dict(audio=audio,stat=row[15:17],patches=patches,
                                                       diagnostics=diagnostics,attempt=row[17],vectors={}))
            require((track_record['audio'],track_record['stat'],track_record['patches'],
                     track_record['diagnostics'],track_record['attempt'])==
                    (audio,row[15:17],patches,diagnostics,row[17]), 'Heads have different producing evidence')
            require(head not in track_record['vectors'], 'Duplicate feature row')
            track_record['vectors'][head]=vector
        require(set(profiles)==set(HEADS) and 0<len(tracks)<=MAX_TRACKS
                and all(set(t['vectors'])==set(HEADS) for t in tracks.values()), 'Incomplete paired heads')
        # Cohorts must contain only the current successful producing attempts.
        # Prior retries, missing tracks or unrelated failed rows are not concealed.
        attempts=conn.execute('SELECT attempt_id,outcome FROM analysis_attempts').fetchall()
        require(len(attempts)==len(tracks)
                and set(attempts)=={(t['attempt'],'success') for t in tracks.values()},
                'Cohort must be fresh, with exactly one successful attempt per track')
    closed_db(path)
    require(file_hash(path)==before, 'Sidecar changed during read')
    return dict(sha256=before, identity=identity, profiles=profiles, tracks=tracks)


def paired_evidence(baseline, candidate, manifest):
    """Return the public aggregate report and private verified cohort records."""
    manifest=manifest.resolve(strict=True)
    require(manifest.is_file() and manifest.stat().st_size<=4*1024*1024, 'Invalid manifest')
    raw=manifest.read_bytes()
    expected=raw.decode('utf-8-sig').splitlines()
    require(0<len(expected)<=MAX_TRACKS and len(expected)==len(set(expected))
            and all(t and t==t.strip() for t in expected), 'Invalid exact-key cohort manifest')
    baseline, candidate = closed_db(baseline), closed_db(candidate)
    require(not baseline.samefile(candidate), 'Two independent cohort DBs required')
    left,right=extract(baseline),extract(candidate)
    a,b=left['identity'],right['identity']
    require(a['keys']!=b['keys'], 'Expected distinct exact profile keys')
    for field in ('label_order','threads','decoder_policy','os','arch'):
        require(a[field]==b[field], 'Uncontrolled recipe/platform difference: '+field)
    for head in HEADS:
        m,n=left['profiles'][head],right['profiles'][head]
        # Preprocessing markers and known native build hashes may differ;
        # do not assert these changes are compatible. Record them for review.
        def invariant(profile):
            return {k:v for k,v in profile.items() if k not in ('hashes','preprocessing')} | {
                'model_content_hashes':{k:v for k,v in profile['hashes'].items() if k not in NATIVE_HASHES}}
        require(invariant(m)==invariant(n), 'Changed model content/labels/aggregation: '+head)
    require(set(left['tracks'])==set(right['tracks'])==set(expected),
            'Cohort differs from independently specified manifest')
    counts={'clean':0,'warned':0,'long':0}
    differences={head:{'compared_values':0,'different_values':0,'different_vectors':0,'max_abs_error':0.0}
                 for head in HEADS}
    for track,t in left['tracks'].items():
        u=right['tracks'][track]
        require((t['audio'],t['stat'])==(u['audio'],u['stat']), 'Source identity/stat mismatch')
        require(t['patches']==u['patches'], 'Patch count mismatch')
        require(t['diagnostics']==u['diagnostics'], 'Decoder observations differ; separate review needed')
        counts['warned' if t['diagnostics']['warning_count'] else 'clean']+=1
        counts['long']+=int(t['patches']>2048)
        for head,(_,dims) in HEADS.items():
            x,y=t['vectors'][head],u['vectors'][head]
            d=differences[head]
            d['compared_values']+=dims
            d['different_vectors']+=int(x!=y)
            for i in range(0,len(x),4):
                xx,yy=x[i:i+4],y[i:i+4]
                d['different_values']+=int(xx!=yy)
                d['max_abs_error']=max(d['max_abs_error'],
                                       abs(struct.unpack('<f',xx)[0]-struct.unpack('<f',yy)[0]))
    equal=all(d['different_values']==0 for d in differences.values())
    def provenance(side):
        return {k:side[k] for k in ('sha256','identity','profiles')}
    report = dict(schema='essentia-exact-parity-evidence-v1',
                status='EXACT_ON_COHORT' if equal else 'DIFFERENT_ON_COHORT',
                baseline=provenance(left),candidate=provenance(right),
                manifest_sha256=hashlib.sha256(raw).hexdigest(),
                paired_tracks=len(left['tracks']),coverage=counts,heads=differences,
                admission_granted=False,source_audio_rehashed=False,
                note='Only stored, linked evidence for two closed successful cohorts. No general equivalence, recovery admission, consumer acceptance or source freshness claim.')

    return report, left, right


def compare(baseline, candidate, manifest):
    # Preserve the aggregate-only v1 report contract.
    return paired_evidence(baseline, candidate, manifest)[0]


if __name__ == '__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--baseline',type=Path,required=True)
    parser.add_argument('--candidate',type=Path,required=True)
    parser.add_argument('--manifest',type=Path,required=True,help='Exact planned track keys, one per line')
    args=parser.parse_args()
    report=compare(args.baseline,args.candidate,args.manifest)
    print(json.dumps(report,indent=2,ensure_ascii=False))
    raise SystemExit(0 if report['status']=='EXACT_ON_COHORT' else 1)
