#!/usr/bin/env python3
"""Actual native EFW1/EFW2 DSP gate, no ONNX weights or library audio."""
import argparse
import hashlib
import json
import math
from pathlib import Path
import struct
import tempfile
import wave
from validate_native_patch_streaming import protocol, require, LEGACY_CAP


def wav(path, samples, rate):
    # Deterministic nonstationary PCM, not a constant/silent signal.
    block = [int(12000 * math.sin(2*math.pi*437*i/rate)
                 + 3000 * math.sin(2*math.pi*983*i/rate))
             for i in range(rate)]
    with wave.open(str(path), 'wb') as f:
        f.setnchannels(1)
        f.setsampwidth(2)
        f.setframerate(rate)
        for start in range(0, samples, rate):
            n = min(rate, samples-start)
            scale = 1 if start//rate % 3 else -1
            f.writeframesraw(struct.pack('<'+'h'*n, *(scale*v for v in block[:n])))


def expected_patches(samples):
    frames = (samples + 255)//256
    return max(0, 1 + (frames-128)//62)


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--worker',type=Path,required=True)
    p.add_argument('--report',type=Path,required=True)
    p.add_argument('--timeout-seconds',type=int,default=600)
    a=p.parse_args()
    worker=a.worker.resolve(strict=True)
    require(a.timeout_seconds > 0,'Invalid timeout')
    results=[]
    with tempfile.TemporaryDirectory(prefix='essentia-real-dsp-') as tmp:
        root=Path(tmp)
        for label,samples,rate in [('boundary', 128*256,16000),
                                   ('tail', 128*256+62*256+1,16000),
                                   ('ordinary',6*16000,16000),
                                   ('resample',6*44100,44100)]:
            source=root/(label+'.wav')
            wav(source,samples,rate)
            old=protocol(worker,source,0,False,root,label+'-efw1',a.timeout_seconds)
            new=protocol(worker,source,0,True,root,label+'-efw2',a.timeout_seconds)
            require(old==new,label+': native Mel bytes differ')
            if rate==16000:
                require(new['count']==expected_patches(samples),label+': incorrect patch count')
            cap=protocol(worker,source,1,True,root,label+'-cap',a.timeout_seconds)
            ref=protocol(worker,source,1,False,root,label+'-old-cap',a.timeout_seconds)
            require(cap==ref and cap['count']==1,label+': cap parity failed')
            results.append({'case':label,'patches':new['count'],'sha256':new['sha256'],'exact':True})
        # Just over the old limit, with a nonaligned tail; independent PCM count.
        samples=(128+2050*62)*256+17
        source=root/'long.wav'
        wav(source,samples,16000)
        old=protocol(worker,source,LEGACY_CAP,False,root,'long-efw1',a.timeout_seconds)
        new=protocol(worker,source,0,True,root,'long-efw2',a.timeout_seconds)
        require(old['count']==LEGACY_CAP and new['count']==expected_patches(samples)
                and old['sha256']==new['prefix_sha256'],'Long native prefix/count mismatch')
        results.append({'case':'long','patches':new['count'],'expected':expected_patches(samples),
                        'prefix_equal':LEGACY_CAP,'sha256':new['sha256']})
    a.report.parent.mkdir(parents=True,exist_ok=True)
    report={'status':'PASS','worker_sha256':hashlib.sha256(worker.read_bytes()).hexdigest(),
            'cases':results,'scope':'actual native synthetic WAV DSP; not full-tail independent ONNX parity'}
    a.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(report,indent=2))


if __name__=='__main__':
    main()
