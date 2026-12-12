#!/usr/bin/env python3
"""Actual EFW2 PCM-streaming prototype parity, without models or private audio."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import wave
from test_native_patch_streaming_dsp import wav, expected_patches
from validate_native_patch_streaming import protocol, require


def stereo_or_silent(path, rate, samples, silent):
    # Include silence and asymmetric stereo so noise/drop/downmix drift is visible.
    with wave.open(str(path), 'wb') as f:
        f.setnchannels(2)
        f.setsampwidth(2)
        f.setframerate(rate)
        for start in range(0,samples,rate):
            block=bytearray()
            for i in range(start,min(start+rate,samples)):
                left=0 if silent or i<rate//2 else ((i*113)%24001)-12000
                right=0 if silent or i<rate//2 else ((i*71)%8001)-4000
                block.extend(struct.pack('<hh',left,right))
            f.writeframesraw(block)


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--worker',type=Path,required=True)
    p.add_argument('--report',type=Path,required=True)
    p.add_argument('--ffmpeg',type=Path,required=True)
    p.add_argument('--timeout-seconds',type=int,default=600)
    a=p.parse_args()
    worker=a.worker.resolve(strict=True)
    ffmpeg=a.ffmpeg.resolve(strict=True)
    require(a.timeout_seconds>0,'Invalid timeout')
    results=[]
    with tempfile.TemporaryDirectory(prefix='essentia-stream-audio-') as tmp:
        root=Path(tmp)
        def compare(label,source,expected=None,cap=0):
            old=protocol(worker,source,cap,True,root,label+'-buffered',a.timeout_seconds)
            new=protocol(worker,source,cap,True,root,label+'-streaming',a.timeout_seconds,audio_stream=True)
            require(old==new,label+': streaming PCM changes Mel patch bytes')
            if expected is not None:
                require(new['count']==expected,label+': wrong count')
            results.append({'case':label,'patches':new['count'],'sha256':new['sha256']})
        for i,n in enumerate([128*256-1,128*256,128*256+1,
                              (128+62)*256-1,(128+62)*256,(128+62)*256+1]):
            path=root/f'edge-{i}.wav'
            wav(path,n,16000)
            compare(f'edge-{i}',path,expected_patches(n))
        path=root/'silent.wav'
        stereo_or_silent(path,16000,4*16000+17,True)
        compare('silence',path,expected_patches(4*16000+17))
        source=root/'stereo.wav'
        stereo_or_silent(source,44100,6*44100+17,False)
        compare('stereo-resample',source)
        compare('stereo-cap',source,1,1)
        for ext,codec in [('flac','flac'),('mp3','libmp3lame')]:
            path=root/('stereo.'+ext)
            subprocess.run([str(ffmpeg),'-nostdin','-v','error','-i',str(source),
                            '-c:a',codec,str(path)],check=True,timeout=120)
            compare(ext,path)
        n=(128+2050*62)*256+17
        path=root/'long.wav'
        wav(path,n,16000)
        compare('long-full-tail',path,expected_patches(n))
    a.report.parent.mkdir(parents=True,exist_ok=True)
    report={'status':'PASS','cases':results,
            'scope':'actual EFW2 full Mel byte parity between buffered and PCM streaming; no ONNX/RAM claim'}
    a.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(report,indent=2))


if __name__=='__main__':
    main()
