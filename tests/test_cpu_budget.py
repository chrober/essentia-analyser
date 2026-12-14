#!/usr/bin/env python3
"""Exercise the actual CLI with no models, source audio or database."""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

EXE = Path(sys.argv.pop(1)).resolve(strict=True)

def invoke(spec, *, threads=1, dry=False, success=True, allowed=None):
    command=[str(EXE),"probe-cpu-budget","--workers",spec,"--threads",str(threads)]
    if dry: command.append("--dry-run")
    kwargs={}
    if allowed is not None:
        kwargs["preexec_fn"]=lambda:os.sched_setaffinity(0,allowed)
    result=subprocess.run(command,capture_output=True,text=True,timeout=60,**kwargs)
    if not success:
        if result.returncode==0: raise AssertionError("Invalid budget accepted")
        return result.stderr
    if result.returncode!=0: raise AssertionError(result.stderr)
    report=json.loads(result.stdout)
    assert report["database_accessed"] is False and report["inference_performed"] is False
    return report

class CpuBudgetCli(unittest.TestCase):
    def test_explicit_reserve_and_child(self):
        zero=invoke("auto-0",dry=True)["budget"]
        self.assertEqual(zero["requested_reserve"],0)
        self.assertIsNone(zero["applied_cpu_ids"])
        self.assertEqual(zero["enforcement"],"inherited_only")
        cap=zero["analysis_budget"]
        self.assertEqual(zero["planned_workers"],min(8,cap))
        self.assertEqual(invoke(f"auto-{cap}",success=False).count("leaves no analysis capacity"),1)
        if cap<2: self.skipTest("Runner has fewer than two effective CPUs")
        dry=invoke("auto-1",dry=True)["budget"]
        self.assertEqual(dry["analysis_budget"],cap-1)
        self.assertIsNone(dry["applied_cpu_ids"])
        actual=invoke("auto-1")
        report=actual["budget"]
        self.assertEqual(report["analysis_budget"],cap-1)
        self.assertEqual(report["planned_workers"],min(8,cap-1))
        if sys.platform=="darwin":
            self.assertEqual(report["enforcement"],"parallelism_budget_only")
            self.assertIsNone(report["applied_cpu_ids"])
        else:
            self.assertIn(report["enforcement"],("linux_affinity","windows_process_affinity"))
            ids=set(report["applied_cpu_ids"])
            original=set(zero["inherited_cpu_ids"])
            self.assertTrue(ids < original)
            self.assertEqual(len(original-ids),1)
            self.assertEqual(ids,set(actual["child_budget"]["inherited_cpu_ids"]))
            self.assertEqual(ids,set(dry["planned_cpu_ids"]))
        if cap>=3:
            two=invoke("auto-1",threads=2,dry=True)["budget"]
            self.assertEqual(two["planned_workers"],1)
            self.assertEqual(two["threads_per_worker"],2)

    def test_bad_values_and_no_database_created(self):
        for spec in ("auto-","auto--1","auto-+1","auto-1.0","auto-99999999999999999999999999"):
            invoke(spec,success=False)
        invoke("auto-0",threads=0,success=False)
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            db=Path(d)/"must-not-exist.db"
            result=subprocess.run([str(EXE),"scan-features","--source-root",d,"--db",str(db),"--workers","auto-999999"],capture_output=True,timeout=30)
            self.assertNotEqual(result.returncode,0)
            self.assertFalse(db.exists())

    @unittest.skipUnless(sys.platform=="linux","Linux inherited affinity")
    def test_noncontiguous_inherited_mask(self):
        ids=sorted(os.sched_getaffinity(0))
        if len(ids)<3: self.skipTest("Runner lacks three available CPUs")
        subset={ids[0],ids[-1]}
        zero=invoke("auto-0",dry=True,allowed=subset)["budget"]
        self.assertEqual(set(zero["inherited_cpu_ids"]),subset)
        if zero["analysis_budget"]<2:self.skipTest("Runner quota limits effective capacity")
        result=invoke("auto-1",allowed=subset)
        self.assertEqual(len(result["budget"]["applied_cpu_ids"]),1)
        self.assertTrue(set(result["budget"]["applied_cpu_ids"])<subset)
        self.assertEqual(result["budget"]["applied_cpu_ids"],result["child_budget"]["inherited_cpu_ids"])
        self.assertEqual(set(os.sched_getaffinity(0)),set(ids))

if __name__=="__main__":unittest.main(verbosity=2)
