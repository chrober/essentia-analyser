import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts'))
import cross_platform_source_check as probe


class CrossPlatformSourceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / 'music'
        self.root.mkdir()
        self.song = self.root / 'song.flac'
        self.song.write_bytes(b'ABCD')
        self.stat = self.song.stat()
        self.row = dict(track='song.flac', file_size=4,
                        modified_ns=self.stat.st_mtime_ns,
                        sha256=hashlib.sha256(b'ABCD').hexdigest())
        self.path = Path(self.temp.name) / 'manifest.json'
        self.path.write_text(json.dumps({'tracks': [self.row]}), encoding='utf-8')
        self.rows, self.pin = probe.manifest(self.path)
        self.first = self.observe()

    def observe(self):
        return probe.observe(self.root, self.rows, self.pin)

    def compare(self, a, b):
        return probe.compare(self.rows, self.pin, a, b)

    def test_exact_and_different_stat(self):
        self.assertEqual(self.compare(self.first, self.first)['counts'],
                         {'stored_bytes_exact_stat': 1})
        os.utime(self.song, ns=(self.stat.st_atime_ns, self.stat.st_mtime_ns + 2_000_000_000))
        second = self.observe()
        report = self.compare(self.first, second)
        self.assertEqual(report['counts'], {'stored_bytes_different_stat': 1})
        self.assertEqual(report['host_stat_counts'], {'different_mtime': 1})
        self.assertEqual(report['differences'][0]['second_minus_first_ns'],
                         self.song.stat().st_mtime_ns - self.stat.st_mtime_ns)

    def test_same_size_changed_bytes_not_reused(self):
        self.song.write_bytes(b'WXYZ')
        os.utime(self.song, ns=(self.stat.st_atime_ns, self.stat.st_mtime_ns))
        second = self.observe()
        self.assertEqual(self.compare(self.first, second)['counts'],
                         {'different_current_bytes': 1})
        self.assertEqual(self.compare(second, second)['counts'],
                         {'same_current_bytes_not_stored': 1})

    def test_changed_size_is_unverified(self):
        self.song.write_bytes(b'LONGER')
        second = self.observe()
        self.assertEqual(second['samples'][0]['status'], 'size_mismatch')
        self.assertEqual(self.compare(self.first, second)['counts'], {'unverified_pair': 1})

    def test_link_rejected(self):
        self.song.unlink()
        try:
            self.song.symlink_to(self.path)
        except OSError:
            self.skipTest('Creating symlink unavailable')
        self.assertEqual(self.observe()['samples'][0]['status'], 'unverified')

    def test_invalid_key_and_manifest_binding(self):
        for key in ('../escape', 'C:/x', '/absolute', 'abc/..', 'a\\b',
                    'foo/CON.mp3', 'trailing.', 'abc//def', 'LPT¹.txt'):
            self.assertFalse(probe.portable_key(key), key)
        self.assertTrue(probe.portable_key('Artist/Älbum/song.flac'))
        with self.assertRaises(ValueError):
            self.compare(self.first, dict(self.first, manifest_sha256='0'*64))
        self.path.write_text(json.dumps({'tracks': [self.row, self.row]}), encoding='utf-8')
        with self.assertRaises(ValueError):
            probe.manifest(self.path)


if __name__ == '__main__':
    unittest.main()
