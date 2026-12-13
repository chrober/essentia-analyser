#!/usr/bin/env python3
"""Prepare and verify private, explicit directional profile review decisions.

Read-only cohort/audio validation. No scanner admission or database writes.
"""
import argparse
import hashlib
import json
import os
import sqlite3
from pathlib import Path
import stat
import sys

from compare_profile_parity_evidence import (
    HEADS, paired_evidence, digest, valid_hash, closed_db, file_hash, require, load_historical,
)

SCHEMA = 'essentia-profile-admission-review-v1'
OBSERVED = 'observed-content-only'
ORDINARY = 'ordinary-clean-2048'
MAX_REVIEW_BYTES = 4 * 1024 * 1024
MAX_BUNDLE_BYTES = 32 * 1024 * 1024
MAX_POLICIES = 16
MAX_AUDIO_BYTES = 16 * 1024**3
PATCH_LIMIT = 2048
PREFIX = 'experimental-essentia-cpp-dsp-v1-decoder-guard-'
MODES = {
    'v1-unvalidated': (),
    'patch-stream-v1-unvalidated': ('native-patch-streaming-v1',),
    'pcm-stream-v1-unvalidated': ('native-pcm-streaming-v1',),
}


def stable_stamp(st):
    return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns


def source_path(root, key):
    parts = key.split('/')
    require(key == key.strip() and '\\' not in key and '\0' not in key
            and all(p not in ('', '.', '..') and ':' not in p for p in parts),
            'Invalid source-relative cohort key')
    path = root
    for part in parts:
        path = path / part
        meta = path.lstat()
        require(not stat.S_ISLNK(meta.st_mode)
                and not (getattr(meta, 'st_file_attributes', 0) & 0x400),
                'Linked/reparse cohort source refused')
    resolved = path.resolve(strict=True)
    require(root in resolved.parents and resolved.is_file(),
            'Cohort source must be a regular file within the declared root')
    return resolved


def source_stamp(path):
    # Compare like-for-like metadata obtained from independently opened file
    # handles. Windows path stat and handle stat can disagree transiently
    # (e.g. cached directory metadata after a recent close). Do not relax
    # identity or timestamp equality or retry a mismatching content hash.
    with path.open('rb') as f:
        meta = os.fstat(f.fileno())
        require(stat.S_ISREG(meta.st_mode), 'Cohort source must be a regular file')
        return stable_stamp(meta)


def hash_source(path, size):
    before = source_stamp(path)
    require(before[2] == size and size > 0,
            'Cohort source size differs from stored evidence')
    h = hashlib.sha256()
    remaining = size
    with path.open('rb') as f:
        # Bound actual bytes read even if the file grows during hashing.
        require(stable_stamp(os.fstat(f.fileno())) == before,
                'Source changed before hash')
        while remaining:
            block = f.read(min(remaining, 65536))
            require(block, 'Source shortened during hash')
            h.update(block)
            remaining -= len(block)
        require(not f.read(1) and stable_stamp(os.fstat(f.fileno())) == before,
                'Source changed during hash')
    require(source_stamp(path) == before, 'Source changed after hash')
    return h.hexdigest(), before


def validate_profile(side):
    """Version 1 intentionally admits only known guarded native pipelines."""
    identity = side['identity']
    policy = identity['decoder_policy']
    require(policy in ('accept', 'reject'), 'Explicit native decoder policy required')
    prefix = PREFIX + policy + '-'
    modes = set()
    for profile in side['profiles'].values():
        preprocessing = profile['preprocessing']
        require(isinstance(preprocessing, str) and preprocessing.startswith(prefix), 'Unknown/unguarded preprocessing')
        mode = preprocessing[len(prefix):]
        require(mode in MODES and tuple(identity['improvements']) == MODES[mode],
                'Unknown or unsupported preprocessing/improvement combination')
        require(all(valid_hash(profile['hashes'].get(name)) for name in (
            'essentia_cpp_worker_binary_sha256',
            'essentia_cpp_native_deployment_manifest_sha256')),
            'Known native worker and deployment hashes required')
        modes.add(mode)
    require(len(modes) == 1, 'Mixed native pipeline modes')
    require(identity['os'] in ('windows', 'linux', 'macos')
            and identity['arch'] in ('x86_64', 'aarch64'), 'Unsupported review platform')
    return modes.pop()


def membership(track):
    d = track['diagnostics']
    return dict(audio_sha256=track['audio'], file_size=track['stat'][0],
                patches=track['patches'], diagnostic_sha256=digest(d),
                diagnostic_class=('clean' if d['stderr_lines'] == 0 else
                                  'warned' if d['warning_count'] else 'other-stderr'))


def binding(baseline, candidate, manifest, source_root, historical=None):
    report, left, right = paired_evidence(baseline, candidate, manifest, historical)
    require(report['status'] == 'EXACT_ON_COHORT', 'Exact parity required for review')
    source_mode, target_mode = validate_profile(left), validate_profile(right)
    # This is an allowlist of reviewable transitions, not automatic compatibility.
    # Reverse and unrelated transitions are not inferred.
    rank = {'v1-unvalidated': 0, 'patch-stream-v1-unvalidated': 1,
            'pcm-stream-v1-unvalidated': 2}
    require(rank[source_mode] <= rank[target_mode], 'Unsupported directional transition')
    root = source_root.resolve(strict=True)
    require(root.is_dir(), 'Use a private closed cohort source directory')
    total = sum(t['stat'][0] for t in left['tracks'].values())
    require(0 < total <= MAX_AUDIO_BYTES, 'Bounded source cohort required')
    members, stamps, paths = {}, {}, set()
    for key, track in sorted(left['tracks'].items()):
        path = source_path(root, key)
        require(path not in paths, 'Duplicate resolved source path')
        paths.add(path)
        audio_hash, stamp = hash_source(path, track['stat'][0])
        require(audio_hash == track['audio'] == right['tracks'][key]['audio'],
                'Independent source audio hash differs from producing evidence')
        stamps[key] = (path, stamp)
        member = membership(track)
        members[digest(member)] = member
    for key, (path, stamp) in stamps.items():
        require(source_path(root, key) == path and source_stamp(path) == stamp,
                'Cohort changed before review completed')
    # Catch a DB/manifest mutation after the original evidence extraction too.
    require(file_hash(closed_db(baseline)) == report['baseline']['sha256']
            and file_hash(closed_db(candidate)) == report['candidate']['sha256']
            and file_hash(manifest) == report['manifest_sha256'],
            'Cohort evidence changed during source verification')
    observed = [members[key] for key in sorted(members)]
    ordinary = len({m['audio_sha256'] for m in observed
                    if m['diagnostic_class'] == 'clean' and m['patches'] <= PATCH_LIMIT})
    return dict(direction='baseline-to-candidate', evidence=report,
                evidence_sha256=digest(report), source_audio_rehashed=True,
                observed_content=observed, distinct_ordinary_clean_content=ordinary,
                source_mode=source_mode, target_mode=target_mode,
                scope_contract={
                    'all_scopes': {'exact_producing_profile_and_recipe': True,
                                   'original_executable_and_native_build': True,
                                   'same_reviewed_platform': True,
                                   'current_source_sha256_verified': True,
                                   'complete_guarded_diagnostics': True,
                                   'recovered_audio_allowed': False},
                    OBSERVED: {'require_membership_tuple': True},
                    ORDINARY: {'require_membership_tuple': False, 'max_patches': PATCH_LIMIT,
                               'warning_count': 0, 'stderr_lines': 0,
                               'reviewed_extrapolation': True},
                })


def prepare(baseline, candidate, manifest, source_root, historical=None):
    facts = binding(baseline, candidate, manifest, source_root, historical)
    return dict(schema=SCHEMA, binding=facts, decision='pending',
                reviewer='', rationale='', limitations='',
                scope_by_head={head: None for head in HEADS})


def unique_pairs(items):
    result = {}
    for key, value in items:
        require(key not in result, 'Duplicate JSON field')
        result[key] = value
    return result


def read_review(path, expected_sha256):
    require(valid_hash(expected_sha256), 'Trusted review SHA-256 pin required')
    with path.open('rb') as f:
        raw = f.read(MAX_REVIEW_BYTES + 1)
    require(0 < len(raw) <= MAX_REVIEW_BYTES, 'Invalid review size')
    require(hashlib.sha256(raw).hexdigest() == expected_sha256,
            'Review does not match independently trusted SHA-256 pin')
    return json.loads(raw.decode('utf-8-sig'), object_pairs_hook=unique_pairs,
                      parse_constant=lambda _: require(False, 'Nonfinite JSON value'))


def text_field(value):
    return isinstance(value, str) and 0 < len(value.strip()) <= 8192 and len(value) <= 8192


def verified_review(review, expected_sha256, baseline, candidate, manifest, source_root, historical=None):
    decision = read_review(review, expected_sha256)
    require(isinstance(decision, dict) and set(decision) == {
        'schema', 'binding', 'decision', 'reviewer', 'rationale', 'limitations', 'scope_by_head'},
        'Unexpected review fields')
    require(decision['schema'] == SCHEMA and decision['decision'] == 'approved',
            'Explicit approved v1 decision required')
    require(all(text_field(decision[k]) for k in ('reviewer', 'rationale', 'limitations')),
            'Reviewer, rationale and limitations required')
    facts = binding(baseline, candidate, manifest, source_root, historical)
    # Canonical serialization also distinguishes booleans from integers.
    require(digest(decision['binding']) == digest(facts), 'Review binding differs from verified evidence')
    scopes = decision['scope_by_head']
    require(isinstance(scopes, dict) and set(scopes) == set(HEADS),
            'Explicit scope or null required for each head')
    admitted = {}
    evidence = facts['evidence']
    for head, scope in scopes.items():
        if scope is None:
            continue
        require(isinstance(scope, dict) and set(scope) == {'kind', 'rationale'}
                and scope['kind'] in (OBSERVED, ORDINARY) and text_field(scope['rationale']),
                'Invalid head scope')
        source = evidence['baseline']['identity']['keys'][head]
        target = evidence['candidate']['identity']['keys'][head]
        require(source != target, 'Exact same-key head does not require admission')
        if scope['kind'] == ORDINARY:
            require(facts['distinct_ordinary_clean_content'] > 0,
                    'No ordinary clean exact-content evidence for reviewed extrapolation')
        admitted[head] = dict(source_model_key=source, target_model_key=target,
                              scope=scope['kind'], scope_rationale=scope['rationale'])
    require(admitted, 'At least one explicitly reviewed head required')
    result = dict(schema='essentia-profile-admission-verification-v1',
                status='REVIEWED_DECISION_VERIFIED', review_sha256=expected_sha256,
                evidence_sha256=facts['evidence_sha256'],
                direction=facts['direction'], heads=admitted,
                source_recipe_key=evidence['baseline']['identity']['recipe_key'],
                target_recipe_key=evidence['candidate']['identity']['recipe_key'],
                reviewer=decision['reviewer'], runtime_activation=False,
                admission_granted=False,
                note='Verified review contract, not a scanner/consumer authorization. '
                     'Reviewer identity is an assertion; trust requires an independently '
                     'authorized review digest. Generalization remains a review judgment.')

    return result, facts


def verify(review, expected_sha256, baseline, candidate, manifest, source_root, historical=None):
    return verified_review(review, expected_sha256, baseline, candidate, manifest, source_root, historical)[0]


def compile_runtime_policy(review, expected_sha256, baseline, candidate, manifest, source_root, historical=None):
    """Compile only a verified review; caller must explicitly trust the output digest."""
    result, facts = verified_review(review, expected_sha256, baseline, candidate, manifest, source_root, historical)
    require(set(result['heads']) == set(HEADS),
            'Runtime v1 requires both genre and moodtheme to be explicitly reviewed')
    evidence = facts['evidence']
    return dict(schema='essentia-runtime-admission-policy-v1',
                direction='baseline-to-candidate', review_sha256=expected_sha256,
                evidence_sha256=facts['evidence_sha256'],
                source=evidence['baseline'], target=evidence['candidate'],
                scopes={head: result['heads'][head]['scope'] for head in HEADS},
                observed_content=facts['observed_content'])


def bundle_policies(members):
    """Package independently pinned policies without synthesizing approvals."""
    require(2 <= len(members) <= MAX_POLICIES, 'Bundle requires 2 to 16 policies')
    result, pins, sources = [], set(), set()
    target = None
    for path, pin in members:
        require(valid_hash(pin), 'Independently trusted member SHA-256 required')
        with Path(path).open('rb') as f:
            raw = f.read(MAX_REVIEW_BYTES + 1)
        require(0 < len(raw) <= MAX_REVIEW_BYTES and hashlib.sha256(raw).hexdigest() == pin,
                'Member policy size or trusted SHA-256 mismatch')
        text = raw.decode('utf-8')
        p = json.loads(text, object_pairs_hook=unique_pairs,
                       parse_constant=lambda _: require(False, 'Nonfinite JSON value'))
        require(isinstance(p, dict) and p.get('schema') == 'essentia-runtime-admission-policy-v1'
                and p.get('direction') == 'baseline-to-candidate',
                'Bundle members must be compiled directional v1 policies')
        source = digest(p['source']['identity'])
        current = (p['target']['identity'], p['target']['profiles'])
        require(target is None or target == current, 'All policies must bind the same exact target')
        require(pin not in pins and source not in sources, 'Duplicate member policy or source identity')
        target = current
        pins.add(pin)
        sources.add(source)
        result.append(dict(sha256=pin, json=text))
    return dict(schema='essentia-runtime-admission-bundle-v1', policies=result)


def write_policy(path, policy, source_root):
    root = source_root.resolve(strict=True)
    parent = path.parent.resolve(strict=True)
    require(parent != root and root not in parent.parents,
            'Keep runtime policy outside source audio root')
    raw = (json.dumps(policy, ensure_ascii=False, indent=2, allow_nan=False) + '\n').encode('utf-8')
    limit = MAX_BUNDLE_BYTES if policy['schema'] == 'essentia-runtime-admission-bundle-v1' else MAX_REVIEW_BYTES
    require(len(raw) <= limit, 'Runtime policy exceeds size bound')
    with path.open('xb') as f:
        f.write(raw)
    return hashlib.sha256(raw).hexdigest()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    for command in ('prepare', 'verify'):
        p = sub.add_parser(command)
        for field in ('baseline', 'candidate', 'manifest', 'source-root'):
            p.add_argument('--' + field, type=Path, required=True)
        p.add_argument('--historical-baseline', type=Path)
        p.add_argument('--historical-baseline-sha256')
        if command == 'prepare':
            p.add_argument('--output', type=Path, required=True,
                           help='New private UTF-8 review template; never overwritten')
        else:
            p.add_argument('--review', type=Path, required=True)
            p.add_argument('--policy-output', type=Path, help='Compile a new private pinned runtime policy after verification')
            p.add_argument('--expected-review-sha256', required=True,
                           help='Independently authorized exact review file SHA-256')
    b = sub.add_parser('bundle', help='Package independently trusted compiled policies')
    b.add_argument('--member', nargs=2, action='append', required=True, metavar=('PATH', 'SHA256'))
    b.add_argument('--output', type=Path, required=True)
    b.add_argument('--source-root', type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        if args.command == 'bundle':
            policy = bundle_policies(args.member)
            pin = write_policy(args.output, policy, args.source_root)
            print(json.dumps(dict(status='RUNTIME_POLICY_BUNDLE_COMPILED', policy_sha256=pin,
                                  member_policy_sha256s=[p['sha256'] for p in policy['policies']],
                                  admission_granted=False, runtime_activation=False), indent=2))
            return 0
        historical = (load_historical(args.historical_baseline, args.historical_baseline_sha256)
                      if args.historical_baseline is not None or args.historical_baseline_sha256 is not None else None)
        inputs = (args.baseline, args.candidate, args.manifest, args.source_root, historical)
        if args.command == 'prepare':
            root = args.source_root.resolve(strict=True)
            parent = args.output.parent.resolve(strict=True)
            require(parent != root and root not in parent.parents,
                    'Keep private review output outside source audio root')
            result = prepare(*inputs)
            with args.output.open('x', encoding='utf-8', newline='\n') as f:
                json.dump(result, f, ensure_ascii=False, indent=2, allow_nan=False)
                f.write('\n')
            print('Pending private review template created.')
        else:
            if args.policy_output:
                policy = compile_runtime_policy(args.review, args.expected_review_sha256, *inputs)
                pin = write_policy(args.policy_output, policy, args.source_root)
                print(json.dumps(dict(status='RUNTIME_POLICY_COMPILED', policy_sha256=pin,
                                      review_sha256=args.expected_review_sha256,
                                      admission_granted=False, runtime_activation=False), indent=2))
            else:
                result = verify(args.review, args.expected_review_sha256, *inputs)
                print(json.dumps(result, indent=2, ensure_ascii=False))
    except (ValueError, OSError, TypeError, KeyError, sqlite3.Error) as error:
        print('REVIEW REFUSED: ' + str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
