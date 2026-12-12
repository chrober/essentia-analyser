"""External scan-tree measurement, optional development-only psutil dependency.

Sample simultaneous resident totals, never add per-process high-water marks.
Only scanner descendants, no system-wide memory attributed to the scan.
"""
import os
import subprocess
import time


def require_psutil():
    try:
        import psutil
    except ImportError as exc:
        raise RuntimeError("Optional benchmark dependency missing: install psutil in a private Python environment") from exc
    return psutil


def ensure_idle(psutil, executables):
    names = {path.name.casefold() for path in executables}
    names.update({'essentia-analyser.exe','essentia-worker.exe','bliss-essentia-worker.exe',
                  'bliss-mood.exe','essentia-analyser','essentia-worker','bliss-essentia-worker','bliss-mood'})
    active = [p.pid for p in psutil.process_iter(['name'])
              if (p.info.get('name') or '').casefold() in names]
    if active:
        raise RuntimeError(f"Existing analyser/native worker processes found (PIDs {active}); do not benchmark during a library scan")


def identity(proc):
    return proc.pid, proc.create_time()


def members(root):
    # psutil checks process identity for children(); protect against PID reuse
    # and keep the original Process handles for subsequent liveness checks.
    if not root.is_running():
        raise RuntimeError("Scanner process exited")
    return {identity(p):p for p in [root,*root.children(recursive=True)]}


def sample(root, psutil, windows):
    """Return a complete best-effort snapshot or None for a membership race."""
    try:
        before = members(root)
        root_id = identity(root)
        rss = private = root_rss = child_rss = 0
        for key,p in before.items():
            if not p.is_running():
                return None, before
            memory=p.memory_info()
            rss += memory.rss
            if windows:
                private += memory.private
            if key==root_id:
                root_rss=memory.rss
            else:
                child_rss+=memory.rss
        after=members(root)
        if before.keys()!=after.keys() or not all(p.is_running() for p in before.values()):
            return None, before | after
        return dict(working_set_bytes=rss, private_bytes=private if windows else None,
                    scanner_working_set_bytes=root_rss, child_working_set_bytes=child_rss,
                    descendants=len(before)-1), before
    except (psutil.NoSuchProcess, psutil.AccessDenied, RuntimeError):
        return None, {}


class TreeMetrics:
    def __init__(self):
        self.complete=0
        self.incomplete=0
        self.with_children=0
        self.max_descendants=0
        self.peak={}
        self.last=None
        self.max_gap=0.0

    def add(self, observed, now):
        if self.last is not None:
            self.max_gap=max(self.max_gap,now-self.last)
        self.last=now
        if observed is None:
            self.incomplete+=1
            return
        self.complete+=1
        self.with_children+=int(observed['descendants']>0)
        self.max_descendants=max(self.max_descendants,observed['descendants'])
        for key,value in observed.items():
            if key!='descendants' and value is not None:
                self.peak[key]=max(self.peak.get(key,0),value)

    def report(self, wall_seconds, interval_ms):
        if self.complete<3 or self.with_children<3 or self.max_descendants<1:
            raise RuntimeError("Inconclusive process-tree measurement: insufficient complete samples with native descendants")
        return dict(wall_seconds=wall_seconds, complete_samples=self.complete,
                    incomplete_samples=self.incomplete, samples_with_descendants=self.with_children,
                    max_observed_descendants=self.max_descendants,
                    requested_interval_ms=interval_ms, max_sampling_gap_seconds=self.max_gap,
                    **{'peak_'+key:value for key,value in self.peak.items()})


def wait_measured(proc, timeout, interval_ms, metrics, psutil):
    started=time.monotonic()
    accumulator=TreeMetrics()
    seen={}
    try:
        root=psutil.Process(proc.pid)
    except psutil.NoSuchProcess:
        raise RuntimeError("Scanner exited before measurement began")
    root_id=identity(root)
    while proc.poll() is None:
        now=time.monotonic()
        if now-started>=timeout:
            raise subprocess.TimeoutExpired(proc.args,timeout)
        observed, processes=sample(root,psutil,os.name=='nt')
        seen.update(processes)
        accumulator.add(observed,now)
        # Keep the cadence independent of song completions, without spinning.
        elapsed=time.monotonic()-now
        time.sleep(max(0.001,interval_ms/1000-elapsed))
    wall=time.monotonic()-started
    if proc.returncode:
        return proc.returncode
    # Never certify a successful run if a previously observed descendant is
    # still alive. Do not terminate processes outside the cooperative scanner.
    for key,p in seen.items():
        if key==root_id:
            continue
        try:
            if p.is_running() and p.status()!=psutil.STATUS_ZOMBIE:
                raise RuntimeError("Observed native descendant still running after scanner exit")
        except psutil.NoSuchProcess:
            pass
    metrics.update(accumulator.report(wall,interval_ms))
    return proc.returncode
