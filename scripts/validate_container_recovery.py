#!/usr/bin/env python3
"""Private opt-in native/ONNX validation; never writes a feature DB or audio source."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    digest = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(65536), b''):
            digest.update(chunk)
    return digest.hexdigest()


def extract_reference(src, dst):
    # Independent byte-slicing reference for this specific evidence class.
    with src.open('rb') as f:
        header = f.read(10)
        require(len(header) == 10 and header[:3] == b'ID3'
                and header[3] in (3, 4) and header[4:6] == b'\0\0'
                and all(b < 128 for b in header[6:]), 'Not a supported ID3 prefix')
        tag = 0
        for b in header[6:]:
            tag = tag * 128 + b
        require(0 < tag <= 16*1024*1024, 'ID3 tag size unsupported')
        offset = 10 + tag
        f.seek(offset)
        riff = f.read(12)
        require(len(riff) == 12 and riff[:4] == b'RIFF' and riff[8:] == b'WAVE',
                'No exact RIFF reference')
        length = 8 + struct.unpack('<I', riff[4:8])[0]
        require(12 <= length <= 512*1024*1024 and offset + length == src.stat().st_size,
                'RIFF length mismatch')
        f.seek(offset)
        with dst.open('xb') as out:
            remaining = length
            while remaining:
                chunk = f.read(min(65536, remaining))
                require(bool(chunk), 'Truncated reference')
                out.write(chunk)
                remaining -= len(chunk)
    return offset, length


def compare(a, b):
    require(a['patches_analyzed'] == b['patches_analyzed'], 'Patch count mismatch')
    require(a['sample_rate'] == b['sample_rate'], 'Sample rate mismatch')
    require(set(a['classifications']) == set(b['classifications']) == {'genre', 'moodtheme'},
            'Incomplete heads')
    counts = {}
    for model, n in [('genre', 87), ('moodtheme', 56)]:
        left, right = a['classifications'][model]['scores'], b['classifications'][model]['scores']
        require(set(left) == set(right) and len(left) == n, 'Label/dimension mismatch')
        require(left == right, 'Feature values not exactly equal for ' + model)
        counts[model] = n
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('analyser', 'worker', 'models-dir', 'source', 'output-root'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--ordinary-track', type=Path, required=True,
                        help='Known playable ordinary control file')
    parser.add_argument('--timeout-seconds', type=int, default=1900)
    a = parser.parse_args()
    require(a.timeout_seconds > 0, 'Positive timeout required')
    source, ordinary = a.source.resolve(strict=True), a.ordinary_track.resolve(strict=True)
    analyser, worker = a.analyser.resolve(strict=True), a.worker.resolve(strict=True)
    models, root = a.models_dir.resolve(strict=True), a.output_root.resolve(strict=True)
    require(source.is_file() and ordinary.is_file() and source != ordinary, 'Distinct source/control required')
    require(root.is_dir() and not any(root == p or p in root.parents
            for p in (source.parent, ordinary.parent, analyser.parent, worker.parent, models)),
            'Use a separate private local output directory')
    output = Path(tempfile.mkdtemp(prefix='essentia-container-test-', dir=root))
    before = sha(source), sha(ordinary)
    reference = output / 'reference.wav'
    try:
        offset, length = extract_reference(source, reference)
        reference_sha = sha(reference)

        def run(label, path, enabled, expected_failure=False):
            cmd = [str(analyser), 'analyze-features', str(path), '--models-dir', str(models),
                   '--models', 'genre,moodtheme', '--audio-backend', 'essentia',
                   '--essentia-worker', str(worker), '--decoder-warning-policy', 'accept',
                   '--threads', '1', '--json']
            if enabled:
                cmd.append('--container-recovery')
            # The worker has its own hard timeout; allow both guarded attempts.
            p = subprocess.run(cmd, capture_output=True, timeout=a.timeout_seconds)
            (output / (label+'.stderr.log')).write_bytes(p.stderr)
            (output / (label+'.json')).write_bytes(p.stdout)
            if expected_failure:
                require(p.returncode != 0 and b'AudioLoader: Could not open file ' in p.stderr,
                        'Original failure not reproduced; recovery proof inconclusive')
                return None
            require(p.returncode == 0, label+' failed; inspect private stderr')
            return json.loads(p.stdout)

        run('original-disabled', source, False, True)
        recovered = run('original-enabled', source, True)
        direct = run('reference', reference, False)
        base = run('ordinary-disabled', ordinary, False)
        enabled = run('ordinary-enabled', ordinary, True)
        evidence = recovered['decoder_diagnostics']['recovery']
        require(evidence['improvement_id'] == 'container-recovery-v1'
                and evidence['source_offset'] == offset
                and evidence['extracted_bytes'] == length
                and evidence['extracted_sha256'] == reference_sha,
                'Recovery evidence does not match independent reference')
        require(recovered['audio_sha256'] == before[0] and direct['audio_sha256'] == reference_sha,
                'Original and extracted source identity conflated')
        require(not enabled['decoder_diagnostics'].get('recovery'), 'Ordinary track unexpectedly recovered')
        require(enabled['audio_sha256'] == base['audio_sha256'] == before[1],
                'Control source identity mismatch')
        counts = compare(recovered, direct)
        compare(enabled, base)
        require(all(recovered['classifications'][m]['model_key'] != direct['classifications'][m]['model_key']
                    and enabled['classifications'][m]['model_key'] != base['classifications'][m]['model_key']
                    for m in counts), 'Recovery profile not isolated')
        require((sha(source),sha(ordinary)) == before,'Original source bytes changed')
        report = {'status':'PASS','exact_feature_values':sum(counts.values()),
                  'ordinary_exact_feature_values':sum(counts.values()),
                  'recovered_patches':recovered['patches_analyzed'],
                  'ordinary_patches':base['patches_analyzed'],
                  'reference_sha256':reference_sha, 'source_bytes_unchanged':True,
                  'note':'Single recovery case and ordinary control, not universal compatibility evidence'}
        (output/'validation-report.json').write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
        print(json.dumps(report,indent=2))
        print('Private report directory:',output)
    finally:
        reference.unlink(missing_ok=True)


if __name__ == '__main__':
    main()
