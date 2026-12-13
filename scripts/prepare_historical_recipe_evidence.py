#!/usr/bin/env python3
"""Prepare unsigned historical run evidence from a closed, pinned library.

The source revision is an explicit caller assertion for later independent
review, not a proof of which source built the executable. No admission.
"""
import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import sys
from compare_profile_parity_evidence import (
    HEADS, HISTORICAL_SCHEMA, file_hash, valid_hash, require, strict_json,
    model_record, historical_recipe, validate_historical,
)

MAX_LIBRARY_BYTES = 2 * 1024**3


def closed_library(path):
    path = path.resolve(strict=True)
    require(path.is_file() and 0 < path.stat().st_size <= MAX_LIBRARY_BYTES,
            'Invalid or oversized closed library sidecar')
    for suffix in ('-wal', '-shm', '-journal'):
        require(not Path(str(path) + suffix).exists(), 'Close/checkpoint library first')
    return path


def prepare_evidence(db, db_pin, scanner, exe_pin, source_commit):
    db = closed_library(db)
    scanner = scanner.resolve(strict=True)
    require(valid_hash(db_pin) and file_hash(db) == db_pin, 'Library SHA-256 mismatch')
    require(valid_hash(exe_pin) and scanner.is_file() and file_hash(scanner) == exe_pin,
            'Original scanner executable SHA-256 mismatch')
    pins, recipe_keys = set(), set()
    with closing(sqlite3.connect(db.as_uri() + '?mode=ro', uri=True)) as conn:
        conn.execute('PRAGMA query_only=ON')
        conn.execute('BEGIN')
        require(conn.execute('PRAGMA user_version').fetchone()[0] in (3, 4), 'Schema v3 or v4 required')
        require(conn.execute('PRAGMA quick_check').fetchall() == [('ok',)], 'Invalid library SQLite database')
        require(conn.execute('PRAGMA foreign_key_check').fetchone() is None, 'Foreign key violation')
        runs = conn.execute('''SELECT DISTINCT r.run_id,r.settings_json,r.model_keys_json
            FROM analysis_runs r JOIN analysis_attempts a USING(run_id)
            JOIN feature_attempt_links l ON l.attempt_id=a.attempt_id
            JOIN feature_tracks t ON t.track_file=l.track_file AND t.model_id=l.model_id
            WHERE r.executable_sha256=? AND a.outcome='success' ORDER BY r.run_id''', (exe_pin,))
        for _, raw, raw_keys in runs:
            settings, keys = strict_json(raw), strict_json(raw_keys)
            require(isinstance(keys, dict) and set(keys) == set(HEADS), 'Historical producing keys mismatch')
            for head, (_, dims) in HEADS.items():
                row = conn.execute('''SELECT embedding_model,classification_model,models_sha256_json,
                    preprocessing_version,aggregation,classes_json,validated_against_essentia
                    FROM feature_models WHERE model_key=?''', (keys[head],)).fetchone()
                require(row is not None, 'Missing original stored model')
                exact, model = model_record(row)
                require(exact == keys[head] and len(model['labels']) == dims, 'Historical model key mismatch')
                recipe = historical_recipe(settings, keys, head, model)
                recipe_keys.add(recipe['recipe_key'])
            pins.add(hashlib.sha256(raw.encode('utf-8')).hexdigest())
    require(len(recipe_keys) == 1, 'Expected one historical buffered recipe per evidence file')
    closed_library(db)
    require(file_hash(db) == db_pin and file_hash(scanner) == exe_pin,
            'Historical library or executable changed during preparation')
    return validate_historical(dict(schema=HISTORICAL_SCHEMA, source_commit=source_commit,
                library_sha256=db_pin, executable_sha256=exe_pin, run_settings_sha256=sorted(pins)))


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--db', type=Path, required=True)
    p.add_argument('--expected-db-sha256', required=True)
    p.add_argument('--scanner', type=Path, required=True)
    p.add_argument('--expected-executable-sha256', required=True)
    p.add_argument('--source-commit', required=True)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args(argv)
    try:
        proof = prepare_evidence(a.db, a.expected_db_sha256, a.scanner,
                                 a.expected_executable_sha256, a.source_commit)
        raw = (json.dumps(proof, indent=2, allow_nan=False) + '\n').encode('utf-8')
        with a.output.open('xb') as f:
            f.write(raw)
        print(json.dumps(dict(status='HISTORICAL_EVIDENCE_PREPARED',
            evidence_sha256=hashlib.sha256(raw).hexdigest(),
            recorded_run_settings=len(proof['run_settings_sha256']),
            source_commit_asserted=True, admission_granted=False), indent=2))
    except (ValueError, OSError, TypeError, KeyError, sqlite3.Error) as e:
        print('HISTORICAL EVIDENCE REFUSED: ' + str(e), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
