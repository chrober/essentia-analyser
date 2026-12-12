#!/usr/bin/env python3
"""Private full-song ONNX/SQLite parity of buffered EFW2 vs PCM streaming.

Run only after the production scan finishes. Uses new isolated sidecars.
No model download, source repair, profile admission or production DB access.
"""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
from compare_profile_parity_evidence import compare, extract, file_hash, require


def sources(root, manifest):
    keys = manifest.read_text(encoding='utf-8-sig').splitlines()
    require(2 <= len(keys) <= 32 and len(keys)==len(set(keys)), 'Use 2–32 distinct exact relative keys')
    result = {}
    for key in keys:
        parts = key.split('/')
        require(key==key.strip() and '\\' not in key and '\0' not in key
                and all(p not in ('','.','..') and ':' not in p for p in parts),
                'Unsafe relative track key')
        path=root.joinpath(*parts).resolve(strict=True)
        require(root in path.parents and path.is_file(), 'Track must remain within source root')
        result[key]=path
    require(len(set(result.values()))==len(result), 'Duplicate source files')
    return result


def snapshot(paths):
    result={}
    for key,path in paths.items():
        a=path.stat()
        digest=file_hash(path)
        b=path.stat()
        require((a.st_size,a.st_mtime_ns)==(b.st_size,b.st_mtime_ns), 'Source changed during hash')
        result[key]=(digest,b.st_size,b.st_mtime_ns)
    return result


def scan(args, manifest, out, mode):
    db=out/(mode+'.db')
    cmd=[str(args.analyser),'scan-features','--tracks-file',str(manifest),
         '--source-root',str(args.source_root),'--db',str(db),
         '--models-dir',str(args.models_dir),'--models','genre,moodtheme',
         '--audio-backend','essentia','--essentia-worker',str(args.worker),
         '--decoder-warning-policy','accept','--workers',str(args.workers),
         '--threads','1','--max-errors','1','--progress','quiet',
         '--essentia-timeout-seconds',str(args.native_timeout_seconds),
         '--native-'+mode+'-streaming','--json']
    if args.registry:
        cmd.extend(['--registry',str(args.registry)])
    # Cooperative stop request on timeout; never force-kill only the scanner
    # and assume its native workers are gone.
    marker=out/(mode+'.stop')
    cmd.extend(['--cancel-file',str(marker)])
    with (out/(mode+'.summary.json')).open('wb') as stdout, (out/(mode+'.stderr.log')).open('wb') as stderr:
        proc=subprocess.Popen(cmd,stdout=stdout,stderr=stderr)
        try:
            code=proc.wait(timeout=args.scan_timeout_seconds)
        except BaseException:
            if proc.poll() is None:
                marker.touch(exist_ok=True)
                print(f'Stop requested for isolated test PID {proc.pid}; verify exit before using its DB.',flush=True)
            raise
    require(code==0,mode+': scan failed')
    summary=json.loads((out/(mode+'.summary.json')).read_text(encoding='utf-8-sig'))
    require(summary['analyzed']==args.cohort_size and summary['failures']==0
            and summary['missing_files']==0 and not summary.get('cancelled'), 'Incomplete scan')
    return db


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ('analyser','worker','models-dir','source-root','manifest','output-root'):
        parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--registry',type=Path)
    parser.add_argument('--long-key',required=True)
    parser.add_argument('--expected-long-patches',type=int,required=True)
    parser.add_argument('--workers',type=int,choices=[1,2],default=1)
    parser.add_argument('--native-timeout-seconds',type=int,default=3600)
    parser.add_argument('--scan-timeout-seconds',type=int,default=14400)
    args=parser.parse_args()
    require(2048<args.expected_long_patches<=1000000, 'Independent long patch count required')
    require(1<=args.native_timeout_seconds<=7200 and args.scan_timeout_seconds>0, 'Invalid deadlines')
    for name in ('analyser','worker','models_dir','source_root','manifest','output_root'):
        setattr(args,name,getattr(args,name).resolve(strict=True))
    if args.registry:
        args.registry=args.registry.resolve(strict=True)
    require(args.output_root.is_dir() and not any(args.output_root==p or p in args.output_root.parents
            for p in (args.source_root,args.models_dir,args.analyser.parent,args.worker.parent)),
            'Use an isolated output directory outside source/model/binary directories')
    paths=sources(args.source_root,args.manifest)
    require(args.long_key in paths,'Long track missing from cohort')
    args.cohort_size=len(paths)
    out=Path(tempfile.mkdtemp(prefix='essentia-pcm-onnx-',dir=args.output_root))
    print('Private validation directory:',out,flush=True)
    manifest=out/'tracks.txt'
    manifest.write_text('\n'.join(paths)+'\n',encoding='utf-8')
    before=snapshot(paths)
    baseline=scan(args,manifest,out,'patch')
    require(snapshot(paths)==before,'Source changed after buffered scan')
    candidate=scan(args,manifest,out,'pcm')
    require(snapshot(paths)==before,'Source changed after PCM scan')
    evidence=compare(baseline,candidate,manifest)
    require(evidence['status']=='EXACT_ON_COHORT','Stored vectors differ')
    for db,improvement in [(baseline,'native-patch-streaming-v1'),(candidate,'native-pcm-streaming-v1')]:
        side=extract(db)
        require(side['identity']['improvements']==[improvement],'Unexpected producing improvement recipe')
        require(side['tracks'][args.long_key]['patches']==args.expected_long_patches,'Wrong full long count')
        require(any(t['patches']<=2048 for t in side['tracks'].values()),'Ordinary control track required')
        for key,t in side['tracks'].items():
            require(t['audio']==before[key][0],'Stored source digest differs from independent hash')
    evidence.update(validation='essentia-pcm-full-onnx-parity-v1',source_audio_rehashed=True,
                    independent_long_patch_count=args.expected_long_patches,
                    workers=args.workers,scanner_process_tree_memory_measured=False)
    (out/'validation-report.json').write_text(json.dumps(evidence,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(evidence,indent=2))


if __name__=='__main__':
    main()
