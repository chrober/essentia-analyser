#!/usr/bin/env python3
"""Private full-song ONNX/SQLite parity of buffered EFW2 vs PCM streaming.

Run only after the production scan finishes. Uses new isolated sidecars.
No model download, source repair, profile admission or production DB access.
"""
import argparse
import json
from pathlib import Path
import subprocess
import statistics
import tempfile
from compare_profile_parity_evidence import compare, extract, file_hash, require


def sources(root, manifest):
    # Windows temporary paths may use short-name aliases; resolve the root
    # as well as each file before performing the containment check.
    root=root.resolve(strict=True)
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


def scan(args, manifest, out, mode, psutil=None, metrics=None):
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
    if psutil is not None:
        from scan_process_tree_measurement import ensure_idle
        ensure_idle(psutil,(args.analyser,args.worker))
    with (out/(mode+'.summary.json')).open('wb') as stdout, (out/(mode+'.stderr.log')).open('wb') as stderr:
        proc=subprocess.Popen(cmd,stdout=stdout,stderr=stderr)
        try:
            if psutil is None:
                code=proc.wait(timeout=args.scan_timeout_seconds)
            else:
                from scan_process_tree_measurement import wait_measured
                code=wait_measured(proc,args.scan_timeout_seconds,args.sample_interval_ms,metrics,psutil)
        except BaseException:
            if proc.poll() is None:
                marker.touch(exist_ok=True)
                print(f'Stop requested for isolated test PID {proc.pid}; verify exit before using its DB.',flush=True)
            raise
    require(code==0,mode+': scan failed')
    summary=json.loads((out/(mode+'.summary.json')).read_text(encoding='utf-8-sig'))
    require(summary['analyzed']==args.cohort_size and summary['failures']==0
            and summary['missing_files']==0 and not summary.get('cancelled'), 'Incomplete scan')
    if metrics is not None:
        metrics.update(analyzed=summary['analyzed'],configured_workers=summary['workers'],
                       scanner_elapsed_seconds=summary['elapsed_seconds'])
    return db


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ('analyser','worker','models-dir','source-root','manifest','output-root'):
        parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--registry',type=Path)
    parser.add_argument('--long-key',required=True)
    parser.add_argument('--expected-long-patches',type=int,required=True)
    parser.add_argument('--workers',type=int,default=1)
    parser.add_argument('--benchmark-repeats',type=int,choices=[2,3],help='Optional external process-tree benchmark, repeated matched scans (requires psutil)')
    parser.add_argument('--sample-interval-ms',type=int,choices=[25,50,100,250],default=100)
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
    require(1<=args.workers<=args.cohort_size,'Worker count must fit cohort and scanner CPU capacity')
    psutil=None
    if args.benchmark_repeats:
        from scan_process_tree_measurement import require_psutil,ensure_idle
        psutil=require_psutil()
        ensure_idle(psutil,(args.analyser,args.worker))
    out=Path(tempfile.mkdtemp(prefix='essentia-pcm-onnx-',dir=args.output_root))
    print('Private validation directory:',out,flush=True)
    manifest=out/'tracks.txt'
    manifest.write_text('\n'.join(paths)+'\n',encoding='utf-8')
    before=snapshot(paths)
    inputs={name:file_hash(getattr(args,name)) for name in ('analyser','worker')}
    if args.registry:
        inputs['registry']=file_hash(args.registry)
    trials=[]
    reference={}
    mode_identities={}
    evidence=None
    for repeat in range(args.benchmark_repeats or 1):
        run_dir=out if not args.benchmark_repeats else out/f'trial-{repeat+1}'
        run_dir.mkdir(exist_ok=True)
        databases={}
        measurements={}
        modes=['patch','pcm'] if repeat%2==0 else ['pcm','patch']
        for mode in modes:
            metrics={} if psutil is not None else None
            db=scan(args,manifest,run_dir,mode,psutil,metrics)
            require(snapshot(paths)==before,'Source changed after '+mode+' scan')
            for name,digest in inputs.items():
                require(file_hash(getattr(args,name))==digest,'Input binary/registry changed')
            side=extract(db)
            require(side['identity']['executable_sha256']==inputs['analyser'],
                    'Producing scanner hash differs from selected executable')
            require(all(p['hashes'].get('essentia_cpp_worker_binary_sha256')==inputs['worker']
                        for p in side['profiles'].values()),'Producing native worker hash differs from selected executable')
            improvement='native-'+mode+'-streaming-v1'
            require(side['identity']['improvements']==[improvement],'Unexpected producing improvement recipe')
            require(side['tracks'][args.long_key]['patches']==args.expected_long_patches,'Wrong full long count')
            require(any(t['patches']<=2048 for t in side['tracks'].values()),'Ordinary control track required')
            require(set(side['tracks'])==set(paths),'Incomplete cohort')
            for key,t in side['tracks'].items():
                require(t['audio']==before[key][0],'Stored source digest differs from independent hash')
            ident=(side['identity'],side['profiles'])
            require(mode not in mode_identities or mode_identities[mode]==ident,
                    'Profile/build changed between repetitions')
            mode_identities[mode]=ident
            if mode not in reference:
                reference[mode]=db
            databases[mode]=db
            if metrics is not None:
                measurements[mode]=dict(repeat=repeat+1,mode=mode,**metrics)
        pair=compare(databases['patch'],databases['pcm'],manifest)
        require(pair['status']=='EXACT_ON_COHORT','Stored vectors differ')
        if evidence is None:
            evidence=pair
        else:
            for a,b in [(reference['patch'],databases['pcm']),(databases['patch'],reference['pcm'])]:
                require(compare(a,b,manifest)['status']=='EXACT_ON_COHORT','Score drift between repetitions')
        trials.extend(measurements[mode] for mode in modes if mode in measurements)
        if measurements:
            print(json.dumps({'repeat':repeat+1,'measurements':measurements}),flush=True)
    evidence.update(validation='essentia-pcm-full-onnx-parity-v1',source_audio_rehashed=True,
                    independent_long_patch_count=args.expected_long_patches,
                    workers=args.workers,scanner_process_tree_memory_measured=bool(trials))
    if trials:
        medians={}
        for mode in ('patch','pcm'):
            rows=[r for r in trials if r['mode']==mode]
            keys=['wall_seconds','peak_working_set_bytes','peak_scanner_working_set_bytes',
                  'peak_child_working_set_bytes','peak_private_bytes','scanner_elapsed_seconds']
            medians[mode]={key:statistics.median(r[key] for r in rows) for key in keys
                           if all(key in r for r in rows)}
        evidence['process_tree_benchmark']={
            'status':'MEASURED','psutil_version':psutil.__version__,
            'repeats_per_mode':args.benchmark_repeats,'trials':trials,'medians':medians,
            'requested_workers':args.workers,
            'full_requested_concurrency_observed_in_every_trial':
                all(t['max_observed_descendants']>=args.workers for t in trials),
            'scope':'Sampled simultaneous scanner and descendant RSS totals; shared pages may be counted twice. Windows private bytes only. Peaks are lower-bound observations; samples are non-atomic and membership races omitted.',
            'note':'No automatic performance threshold, no full-library throughput or constant-memory claim.',
        }
    (out/'validation-report.json').write_text(json.dumps(evidence,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(evidence,indent=2))


if __name__=='__main__':
    main()
