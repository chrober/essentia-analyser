#!/usr/bin/env python3
"""Read-only cross-host source observation, not an admission or parity proof.
Python 3.10+; use the same private manifest on both hosts. No SQLite access.
"""
import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import stat
import sys

MAX_TRACKS = 32
MAX_FILE_BYTES = 64 * 1024**2
MAX_TOTAL_BYTES = 2 * 1024**3
MAX_JSON_BYTES = 1024**2
HASH = re.compile(r"[0-9a-f]{64}\Z")
RESERVED = re.compile(r"(?:CON|PRN|AUX|NUL|COM[1-9¹²³]|LPT[1-9¹²³])\Z", re.I)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def read_json(path):
    with path.open('rb') as f:
        raw = f.read(MAX_JSON_BYTES + 1)
    require(0 < len(raw) <= MAX_JSON_BYTES, 'JSON size outside limit')
    return json.loads(raw.decode('utf-8-sig')), hashlib.sha256(raw).hexdigest()


def portable_key(key):
    return isinstance(key, str) and bool(key) and key == key.strip() and all(
        p not in ('', '.', '..') and not p.endswith((' ', '.'))
        and not RESERVED.fullmatch(p.split('.')[0].rstrip(' '))
        and not any(ord(c) < 32 or c in '<>:"\\|?*' for c in p)
        for p in key.split('/'))


def manifest(path):
    data, pin = read_json(path)
    require(isinstance(data, dict) and set(data) == {'tracks'}, 'Unexpected manifest shape')
    rows = data['tracks']
    require(isinstance(rows, list) and 1 <= len(rows) <= MAX_TRACKS, 'Use 1..32 tracks')
    seen = set()
    for t in rows:
        require(isinstance(t, dict) and set(t) == {'track', 'sha256', 'file_size', 'modified_ns'}, 'Invalid manifest row')
        require(portable_key(t['track']) and t['track'] not in seen, 'Unsafe or duplicate track key')
        seen.add(t['track'])
        require(isinstance(t['sha256'], str) and HASH.fullmatch(t['sha256']), 'Invalid SHA-256')
        require(type(t['file_size']) is int and 0 < t['file_size'] <= MAX_FILE_BYTES, 'File size exceeds limit')
        require(type(t['modified_ns']) is int and 0 <= t['modified_ns'] < 2**63, 'Invalid timestamp')
    require(sum(t['file_size'] for t in rows) <= MAX_TOTAL_BYTES, 'Planned byte budget exceeded')
    return rows, pin


def link(s):
    return stat.S_ISLNK(s.st_mode) or bool(getattr(s, 'st_file_attributes', 0) & 0x400)


def checked_path(root, key):
    path = root
    parts = key.split('/')
    for i, part in enumerate(parts):
        path = path / part
        s = path.lstat()
        require(not link(s), 'Link or reparse point')
        require(stat.S_ISREG(s.st_mode) if i == len(parts)-1 else stat.S_ISDIR(s.st_mode), 'Unexpected file type')
    require(path.resolve(strict=True).is_relative_to(root), 'Path escaped root')
    return path, s


def same_stat(a, b):
    return a.st_size == b.st_size and a.st_mtime_ns == b.st_mtime_ns and (
        not a.st_ino or not b.st_ino or (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino))


def observe_one(root, t, index):
    try:
        path, before = checked_path(root, t['track'])
        out = dict(sample=index, file_size=before.st_size, modified_ns=before.st_mtime_ns)
        if before.st_size != t['file_size']:
            return dict(out, status='size_mismatch', sha256=None)
        h = hashlib.sha256()
        remaining = t['file_size']
        flags = os.O_RDONLY | getattr(os, 'O_BINARY', 0) | getattr(os, 'O_NOFOLLOW', 0) | getattr(os, 'O_NONBLOCK', 0)
        with os.fdopen(os.open(path, flags), 'rb', buffering=0) as f:
            opened = os.fstat(f.fileno())
            require(stat.S_ISREG(opened.st_mode) and not link(opened) and same_stat(before, opened), 'Source changed before read')
            while remaining:
                chunk = f.read(min(65536, remaining))
                require(bool(chunk), 'Unexpected end of file')
                h.update(chunk)
                remaining -= len(chunk)
            require(not f.read(1), 'Source grew during read')
            after = os.fstat(f.fileno())
            _, current = checked_path(root, t['track'])
            require(same_stat(opened, after) and same_stat(after, current), 'Source changed during read')
        return dict(out, status='observed', sha256=h.hexdigest())
    except (OSError, ValueError) as e:
        return dict(sample=index, status='unverified', os_error=getattr(e, 'errno', None), win_error=getattr(e, 'winerror', None))


def observe(root, rows, pin):
    root = root.resolve(strict=True)
    require(root.is_dir(), 'Invalid music root')
    return dict(schema='essentia-cross-platform-source-observation-v1', manifest_sha256=pin,
                os=platform.system(), arch=platform.machine(), python=platform.python_version(),
                samples=[observe_one(root, t, i) for i,t in enumerate(rows, 1)],
                limitations=['Read-only source sample; no inference, database access or admission.',
                             'Local non-atomic stat and optional inode checks, not the native Rust source guard.',
                             'No cross-host comparison of filesystem IDs; failed reads are unverified.'])


def compare(rows, pin, a, b):
    for report in (a,b):
        require(report.get('schema') == 'essentia-cross-platform-source-observation-v1' and report.get('manifest_sha256') == pin, 'Wrong observation or manifest')
        samples = report.get('samples')
        require(isinstance(samples, list) and len(samples) == len(rows), 'Incomplete sample list')
        for i,s in enumerate(samples,1):
            require(isinstance(s, dict) and s.get('sample') == i and s.get('status') in ('observed','unverified','size_mismatch'), 'Invalid sample')
            if s['status'] == 'observed':
                require(isinstance(s.get('sha256'),str) and HASH.fullmatch(s['sha256']) and type(s.get('modified_ns')) is int and type(s.get('file_size')) is int and s['file_size'] == rows[i-1]['file_size'], 'Invalid observed evidence')
    counts = collections.Counter()
    differences = []
    host_stat_counts = collections.Counter()
    for i,(t,x,y) in enumerate(zip(rows,a['samples'],b['samples']),1):
        if x['status'] != 'observed' or y['status'] != 'observed':
            counts['unverified_pair'] += 1
            continue
        delta = y['modified_ns'] - x['modified_ns']
        host_stat_counts['equal_mtime' if delta == 0 else 'different_mtime'] += 1
        stored = x['sha256'] == y['sha256'] == t['sha256']
        if not stored:
            category = 'same_current_bytes_not_stored' if x['sha256'] == y['sha256'] else 'different_current_bytes'
        else:
            category = 'stored_bytes_exact_stat' if x['modified_ns'] == y['modified_ns'] == t['modified_ns'] else 'stored_bytes_different_stat'
        counts[category] += 1
        if category != 'stored_bytes_exact_stat':
            differences.append(dict(sample=i,category=category,second_minus_first_ns=delta,
                first_minus_stored_ns=x['modified_ns']-t['modified_ns'],second_minus_stored_ns=y['modified_ns']-t['modified_ns']))
    return dict(schema='essentia-cross-platform-source-comparison-v1',manifest_sha256=pin,
                first_os=a.get('os'),first_arch=a.get('arch'),second_os=b.get('os'),second_arch=b.get('arch'),
                samples=len(rows),counts=dict(counts),host_stat_counts=dict(host_stat_counts),differences=differences,
                admission_performed=False, limitations=['Exact bytes of sampled stable reads only; no platform inference parity or timestamp tolerance established.'])


def main():
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest='command',required=True)
    for name in ('observe','compare'):
        q = sub.add_parser(name)
        q.add_argument('--manifest',type=Path,required=True)
        q.add_argument('--output',type=Path,required=True)
        q.add_argument('--expected-manifest-sha256')
        if name == 'observe':
            q.add_argument('--source-root',type=Path,required=True)
        else:
            q.add_argument('--first',type=Path,required=True)
            q.add_argument('--second',type=Path,required=True)
    args = p.parse_args()
    rows,pin = manifest(args.manifest)
    if args.expected_manifest_sha256 is not None:
        require(pin == args.expected_manifest_sha256, 'Manifest SHA-256 mismatch')
    require(not args.output.exists(), 'Output already exists; choose a fresh path')
    if args.command == 'observe':
        # Diagnostic output must be outside the audio tree, never overwritten.
        require(not args.output.resolve().is_relative_to(args.source_root.resolve(strict=True)), 'Output must be outside audio root')
        result = observe(args.source_root,rows,pin)
    else:
        result = compare(rows,pin,read_json(args.first)[0],read_json(args.second)[0])
    with args.output.open('x',encoding='utf-8') as f:
        json.dump(result,f,indent=2,ensure_ascii=False)
        f.write('\n')
    print('Saved:',args.output)
    if args.command == 'observe' and any(s['status']!='observed' for s in result['samples']):
        return 2
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (ValueError,OSError) as exc:
        print(str(exc),file=sys.stderr)
        sys.exit(1)
