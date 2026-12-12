#!/usr/bin/env python3
"""Windows native-only PCM streaming memory benchmark. No library or model data.

Fresh process per trial; identical worker, waveform, protocol and patch count.
Windows kernel peak working-set and pagefile/commit counters are sampled
while the process lives. No ONNX scanner or system-wide RAM measurements.
"""
import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

from test_native_patch_streaming_dsp import wav, expected_patches
from validate_native_patch_streaming import protocol, require


class MemoryCounters(ctypes.Structure):
    _fields_ = [('cb', wintypes.DWORD), ('PageFaultCount', wintypes.DWORD)] + [
        (name, ctypes.c_size_t) for name in (
            'PeakWorkingSetSize', 'WorkingSetSize', 'QuotaPeakPagedPoolUsage',
            'QuotaPagedPoolUsage', 'QuotaPeakNonPagedPoolUsage', 'QuotaNonPagedPoolUsage',
            'PagefileUsage', 'PeakPagefileUsage', 'PrivateUsage')]


def memory_runner(metrics):
    """Run a single child with output redirected by the common wire parser."""
    def run(command, *, input, stdout, stderr, timeout):
        k32 = ctypes.WinDLL('kernel32', use_last_error=True)
        psapi = ctypes.WinDLL('psapi', use_last_error=True)
        k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        k32.OpenProcess.restype = wintypes.HANDLE
        k32.CloseHandle.argtypes = [wintypes.HANDLE]
        k32.CloseHandle.restype = wintypes.BOOL
        psapi.GetProcessMemoryInfo.argtypes = [
            wintypes.HANDLE, ctypes.POINTER(MemoryCounters), wintypes.DWORD]
        psapi.GetProcessMemoryInfo.restype = wintypes.BOOL
        started = time.monotonic()
        rss = commit = reads = 0
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=stdout, stderr=stderr) as child:
            handle = None
            try:
                # Query information + VM read; no privileges or write access.
                handle = k32.OpenProcess(0x0400 | 0x0010, False, child.pid)
                if not handle:
                    raise ctypes.WinError(ctypes.get_last_error())
                child.stdin.write(input)
                child.stdin.close()

                def sample():
                    nonlocal rss, commit, reads
                    c = MemoryCounters()
                    c.cb = ctypes.sizeof(c)
                    if psapi.GetProcessMemoryInfo(handle, ctypes.byref(c), c.cb):
                        rss = max(rss, c.PeakWorkingSetSize)
                        commit = max(commit, c.PeakPagefileUsage)
                        reads += 1

                while child.poll() is None:
                    sample()
                    if time.monotonic() - started > timeout:
                        raise subprocess.TimeoutExpired(command, timeout)
                    time.sleep(0.025)
                sample()  # May fail after exit; retain last successful peaks.
                require(child.returncode == 0, 'Native worker exited unsuccessfully')
                require(reads >= 3 and rss > 0 and commit > 0,
                        'Insufficient successful process-memory samples')
            except BaseException:
                if child.poll() is None:
                    child.kill()
                child.wait()
                raise
            finally:
                if handle:
                    k32.CloseHandle(handle)
        metrics.update(peak_working_set_bytes=rss, peak_commit_bytes=commit,
                       successful_samples=reads, wall_seconds=time.monotonic()-started)
        return subprocess.CompletedProcess(command, child.returncode)
    return run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--worker', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--minutes', type=int, nargs='+', default=[5, 20, 40])
    parser.add_argument('--repeats', type=int, default=3)
    parser.add_argument('--timeout-seconds', type=int, default=900)
    a = parser.parse_args()
    require(os.name == 'nt', 'This benchmark uses Windows kernel process counters')
    require(2 <= len(a.minutes) <= 5 and a.minutes == sorted(set(a.minutes))
            and all(1 <= m <= 120 for m in a.minutes), 'Use 2–5 increasing durations, 1–120 min')
    require(2 <= a.repeats <= 5 and a.timeout_seconds > 0, 'Invalid repetition/deadline')
    worker = a.worker.resolve(strict=True)
    trials = []
    summaries = []
    with tempfile.TemporaryDirectory(prefix='essentia-native-memory-') as tmp:
        root = Path(tmp)
        for minutes in a.minutes:
            samples = minutes * 60 * 16000
            source = root / 'synthetic.wav'
            wav(source, samples, 16000)
            reference = None
            duration_trials = []
            for repeat in range(a.repeats):
                # Alternate execution order to mitigate file-cache/order bias.
                modes = [False, True] if repeat % 2 == 0 else [True, False]
                for streaming in modes:
                    mode = 'pcm-streaming' if streaming else 'buffered-pcm'
                    metrics = {}
                    result = protocol(worker, source, 0, True, root,
                                      f'{minutes}-{repeat}-{mode}', a.timeout_seconds,
                                      audio_stream=streaming, runner=memory_runner(metrics))
                    require(result['count'] == expected_patches(samples), 'Incomplete stream')
                    if reference is None:
                        reference = result
                    require(result == reference, 'Numerical parity failed in memory trial')
                    trial = dict(minutes=minutes, repeat=repeat+1, mode=mode,
                                 patches=result['count'], mel_sha256=result['sha256'], **metrics)
                    duration_trials.append(trial)
                    trials.append(trial)
                    print(json.dumps(trial), flush=True)
            source.unlink()
            medians = {}
            for mode in ('buffered-pcm', 'pcm-streaming'):
                rows = [r for r in duration_trials if r['mode']==mode]
                medians[mode] = {key: statistics.median(r[key] for r in rows) for key in
                                ('peak_working_set_bytes','peak_commit_bytes','wall_seconds')}
            summaries.append(dict(minutes=minutes, patches=reference['count'],
                                  medians=medians))
    first,last = summaries[0],summaries[-1]
    growth = {}
    for mode in ('buffered-pcm','pcm-streaming'):
        growth[mode] = {key: (last['medians'][mode][key]-first['medians'][mode][key]) /
                       (last['minutes']-first['minutes']) for key in
                       ('peak_working_set_bytes','peak_commit_bytes')}
    report = dict(status='MEASURED', worker_sha256=hashlib.sha256(worker.read_bytes()).hexdigest(),
                  scope='Native worker only; fresh process per trial; exact EFW2 Mel parity',
                  sampling='Kernel high-water counters observed every 25ms; last successful sample is a lower bound',
                  os=os.name, repeats=a.repeats, trials=trials, summaries=summaries,
                  observed_growth_bytes_per_minute=growth,
                  note='No automatic RAM pass threshold; review absolute growth, variance and wall time. Not total analyser RSS.')
    a.report.parent.mkdir(parents=True,exist_ok=True)
    a.report.write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(summaries,indent=2))


if __name__ == '__main__':
    main()
