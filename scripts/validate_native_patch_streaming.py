#!/usr/bin/env python3
"""Private real EFW1/EFW2 and ONNX parity gate. No production DB or source writes."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import math

PATCH_BYTES = 128 * 96 * 4
LEGACY_CAP = 2048


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(65536), b''):
            h.update(chunk)
    return h.hexdigest()


def exact(f, n):
    b = f.read(n)
    require(len(b) == n, 'Truncated protocol payload')
    return b


def protocol(worker, source, cap, stream, out, label, timeout, audio_stream=False, runner=subprocess.run):
    require(not audio_stream or stream, 'Audio streaming requires EFW2')
    path = str(source).encode('utf-8')
    require(0 < len(path) <= 16384, 'Invalid source path')
    request = (b'REQ2' if stream else b'REQ1') + struct.pack('<II', len(path), cap) + path
    raw = out / (label + '.bin')
    log = out / (label + '.stderr.log')
    try:
        # Keep test-only wire capture on disk, not a whole-song Python buffer.
        with raw.open('xb') as payload, log.open('xb') as err:
            p = runner([str(worker)] + (['--stream-audio'] if audio_stream else ['--stream-patches'] if stream else []),
                               input=request, stdout=payload, stderr=err, timeout=timeout)
        require(p.returncode == 0, label + ': worker failed')
        digest = hashlib.sha256()
        prefix = hashlib.sha256()
        count = 0

        def patch(f):
            nonlocal count
            b = exact(f, PATCH_BYTES)
            require(all(math.isfinite(v) and v >= 0 for (v,) in struct.iter_unpack('<f', b)),
                    label + ': invalid Mel coefficient')
            digest.update(b)
            if count < LEGACY_CAP:
                prefix.update(b)
            count += 1
        with raw.open('rb') as f:
            require(exact(f, 4) == (b'EFW2' if stream else b'EFW1'), 'Invalid handshake')
            if stream:
                while True:
                    tag = exact(f, 4)
                    if tag == b'PAT2':
                        require(count < 1000000 and (not cap or count < cap), 'Patch limit exceeded')
                        patch(f)
                    elif tag == b'END2':
                        terminal, _, _ = struct.unpack('<IQQ', exact(f, 20))
                        require(terminal == count > 0, 'Invalid terminal count')
                        break
                    else:
                        raise RuntimeError(label + ': expected PAT2/END2, got ' + repr(tag))
            else:
                require(exact(f, 5) == b'RES1\0', label + ': legacy decode failed')
                terminal, _, _ = struct.unpack('<IQQ', exact(f, 20))
                require(0 < terminal <= LEGACY_CAP and (not cap or terminal <= cap), 'Bad EFW1 count')
                for _ in range(terminal):
                    patch(f)
            require(not f.read(1), 'Trailing worker bytes')
        return {'count': count, 'sha256': digest.hexdigest(), 'prefix_sha256': prefix.hexdigest()}
    finally:
        raw.unlink(missing_ok=True)


def analyse(args, source, stream, cap, out, label):
    cmd = [str(args.analyser), 'analyze-features', str(source), '--models-dir', str(args.models_dir),
           '--models', 'genre,moodtheme', '--audio-backend', 'essentia',
           '--essentia-worker', str(args.worker), '--decoder-warning-policy', 'accept',
           '--threads', '1', '--essentia-timeout-seconds', str(args.timeout_seconds), '--json']
    if stream:
        cmd.append('--native-patch-streaming')
    if cap:
        cmd.extend(['--max-patches', str(cap)])
    p = subprocess.run(cmd, capture_output=True, timeout=args.timeout_seconds + 120)
    (out / (label + '.stderr.log')).write_bytes(p.stderr)
    (out / (label + '.json')).write_bytes(p.stdout)
    require(p.returncode == 0, label + ': analysis failed')
    report = json.loads(p.stdout)
    heads = report['classifications']
    require(set(heads) == {'genre', 'moodtheme'}, 'Missing heads')
    for model, n in [('genre', 87), ('moodtheme', 56)]:
        scores = heads[model]['scores']
        require(len(scores) == n and all(math.isfinite(v) and 0 <= v <= 1 for v in scores.values()),
                'Invalid scores')
    return report


def compare(a, b):
    require(a['patches_analyzed'] == b['patches_analyzed'], 'Patch count mismatch')
    require(a['audio_sha256'] == b['audio_sha256'], 'Original hash mismatch')
    for model in ('genre', 'moodtheme'):
        x, y = a['classifications'][model], b['classifications'][model]
        require(x['scores'] == y['scores'], model + ': not bit-identical reported values')
        require(x['model_key'] != y['model_key'], 'Profile identity must remain distinct')
    return 143


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('analyser', 'worker', 'models-dir', 'ordinary-track', 'long-track', 'output-root'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--timeout-seconds', type=int, default=3600)
    parser.add_argument('--expected-long-patches', type=int, required=True,
                        help='Independent count from known decoded PCM length/reference pipeline')
    args = parser.parse_args()
    require(1 <= args.timeout_seconds <= 7200, 'Invalid native deadline')
    require(LEGACY_CAP < args.expected_long_patches <= 1000000, 'Expected count must exceed legacy cap')
    for name in ('analyser', 'worker', 'models_dir', 'ordinary_track', 'long_track', 'output_root'):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    require(args.ordinary_track != args.long_track, 'Distinct control and long source required')
    root = args.output_root
    require(root.is_dir() and not any(root == p or p in root.parents for p in
            (args.ordinary_track.parent, args.long_track.parent, args.analyser.parent,
             args.worker.parent, args.models_dir)), 'Use a separate private output directory')
    out = Path(tempfile.mkdtemp(prefix='essentia-patch-stream-test-', dir=root))
    before = sha(args.ordinary_track), sha(args.long_track)
    short1 = protocol(args.worker,args.ordinary_track,0,False,out,'short-efw1',args.timeout_seconds)
    short2 = protocol(args.worker,args.ordinary_track,0,True,out,'short-efw2',args.timeout_seconds)
    require(short1 == short2, 'Ordinary Mel patch bytes differ')
    long1 = protocol(args.worker,args.long_track,LEGACY_CAP,False,out,'long-prefix-efw1',args.timeout_seconds)
    long2 = protocol(args.worker,args.long_track,0,True,out,'long-full-efw2',args.timeout_seconds)
    require(long1['count'] == LEGACY_CAP and long2['count'] == args.expected_long_patches
            and long1['sha256'] == long2['prefix_sha256'], 'Long stream count or 2048-patch prefix mismatch')
    short_a = analyse(args,args.ordinary_track,False,0,out,'short-onnx-efw1')
    short_b = analyse(args,args.ordinary_track,True,0,out,'short-onnx-efw2')
    short_n = compare(short_a,short_b)
    require(short_a['patches_analyzed'] == short1['count'], 'Ordinary ONNX/Mel count mismatch')
    # A bounded inference prefix validates aggregation separately from long raw prefix parity.
    prefix_a = analyse(args,args.long_track,False,32,out,'long-prefix-onnx-efw1')
    prefix_b = analyse(args,args.long_track,True,32,out,'long-prefix-onnx-efw2')
    prefix_n = compare(prefix_a,prefix_b)
    require(prefix_a['patches_analyzed'] == 32, 'Explicit cap ignored')
    full = analyse(args,args.long_track,True,0,out,'long-full-onnx-efw2')
    require(full['patches_analyzed'] == args.expected_long_patches and full['audio_sha256'] == before[1],
            'Incomplete long ONNX result')
    require((sha(args.ordinary_track),sha(args.long_track)) == before, 'Original bytes changed')
    report = {'status':'PASS','ordinary_patch_count':short1['count'],
              'ordinary_mel_sha256':short1['sha256'],'long_patch_count':long2['count'],
              'long_prefix_patches_equal':LEGACY_CAP,'long_mel_sha256':long2['sha256'],
              'ordinary_exact_scores':short_n,'long_prefix_exact_scores':prefix_n,
              'long_full_scores_finite':True,'source_bytes_unchanged':True,
              'note':'Full long tail count and valid ONNX output, not independent full-song score parity'}
    (out/'validation-report.json').write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(report,indent=2))
    print('Private validation directory:',out)


if __name__ == '__main__':
    main()
