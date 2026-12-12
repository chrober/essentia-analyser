"""Tests for optional external benchmarking; no models, audio, or native binaries."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'scripts'))
from scan_process_tree_measurement import TreeMetrics, wait_measured, require_psutil
from validate_native_pcm_streaming import sources, snapshot


def observation(scanner, child, count, private=None):
    return dict(working_set_bytes=scanner+child, private_bytes=private,
                scanner_working_set_bytes=scanner, child_working_set_bytes=child,
                descendants=count)


class MeasurementTests(unittest.TestCase):
    def test_simultaneous_peaks_not_sum_of_individual_maxima(self):
        m=TreeMetrics()
        for i,s in enumerate([observation(200,100,1,400),
                              observation(100,300,2,350),
                              None,
                              observation(150,50,1,300)]):
            m.add(s,float(i)/10)
        r=m.report(0.5,100)
        self.assertEqual(r['peak_working_set_bytes'],400)
        self.assertEqual(r['peak_scanner_working_set_bytes'],200)
        self.assertEqual(r['peak_child_working_set_bytes'],300)
        self.assertEqual(r['peak_private_bytes'],400)
        self.assertEqual(r['incomplete_samples'],1)
        self.assertEqual(r['samples_with_descendants'],3)
        self.assertEqual(r['max_observed_descendants'],2)
        self.assertAlmostEqual(r['max_sampling_gap_seconds'],0.1)

    def test_no_native_overlap_is_inconclusive(self):
        m=TreeMetrics()
        for i in range(10):
            m.add(observation(100,0,0),i)
        with self.assertRaises(RuntimeError):
            m.report(10,100)

    def test_unsupported_private_metric_is_omitted(self):
        m=TreeMetrics()
        for i in range(3):
            m.add(observation(100,100,1),i)
        self.assertNotIn('peak_private_bytes',m.report(3,100))

    def test_actual_child_process_memory(self):
        try:
            psutil=require_psutil()
        except RuntimeError as exc:
            self.skipTest(str(exc))
        # Fresh subprocess with a real child; both touch allocated pages.
        # Short lifetime, no music files or scanner process involved.
        child_code="import time; x=bytearray(8*1024*1024); time.sleep(1.5)"
        parent_code=("import sys, subprocess; x=bytearray(8*1024*1024); "
                     "p=subprocess.Popen([sys.executable,'-c',"+repr(child_code)+"]); "
                     "raise SystemExit(p.wait())")
        with subprocess.Popen([sys.executable,'-c',parent_code]) as proc:
            metrics={}
            self.assertEqual(wait_measured(proc,15,50,metrics,psutil),0)
        self.assertGreaterEqual(metrics['max_observed_descendants'],1)
        self.assertGreaterEqual(metrics['samples_with_descendants'],3)
        self.assertGreaterEqual(metrics['peak_child_working_set_bytes'],8*1024*1024)
        self.assertGreaterEqual(metrics['peak_working_set_bytes'],16*1024*1024)
        if os.name=='nt':
            self.assertGreater(metrics['peak_private_bytes'],0)

    def test_manifest_and_independent_source_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)
            (root/'a.wav').write_bytes(b'a')
            (root/'b.wav').write_bytes(b'b')
            manifest=root/'tracks.txt'
            manifest.write_text('a.wav\nb.wav\n',encoding='utf-8')
            paths=sources(root,manifest)
            before=snapshot(paths)
            (root/'a.wav').write_bytes(b'changed')
            self.assertNotEqual(before,snapshot(paths))
            for invalid in ['../a.wav\nb.wav\n','a.wav\na.wav\n','a.wav\nx\\y.wav\n']:
                manifest.write_text(invalid,encoding='utf-8')
                with self.assertRaises((ValueError,RuntimeError)):
                    sources(root,manifest)


if __name__=='__main__':
    unittest.main()
