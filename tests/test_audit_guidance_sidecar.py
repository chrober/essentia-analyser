import importlib.util
from pathlib import Path
import sqlite3
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('audit', Path(__file__).resolve().parents[1] / 'scripts/audit_guidance_sidecar.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

class GuidanceAudit(unittest.TestCase):
    def test_partial_exact_coverage(self):
        with tempfile.TemporaryDirectory() as d:
            bliss, side = Path(d)/'bliss.db', Path(d)/'features.db'
            with sqlite3.connect(bliss) as b:
                b.executescript("CREATE TABLE TracksV2(File TEXT, Ignore INTEGER); INSERT INTO TracksV2 VALUES('a',0),('b',NULL),('ignored',1);")
            b.close()
            with sqlite3.connect(side) as s:
                s.executescript("""PRAGMA user_version=3;
                CREATE TABLE feature_models(model_key TEXT,validated_against_essentia INTEGER);
                CREATE TABLE feature_tracks(track_file TEXT,model_id TEXT,capability TEXT,model_key TEXT,scores_f32_le BLOB,audio_sha256 TEXT);
                CREATE TABLE feature_track_state(track_file TEXT,model_id TEXT,model_key TEXT,file_size INTEGER);
                INSERT INTO feature_models VALUES('g',0),('m',1);
                INSERT INTO feature_tracks VALUES('a','genre','genre','g',zeroblob(348),printf('%064d',0)),('a','moodtheme','mood_theme','m',zeroblob(224),printf('%064d',0)),('b','genre','genre','g',zeroblob(348),printf('%064d',0)),('ignored','genre','genre','g',zeroblob(348),printf('%064d',0));
                INSERT INTO feature_track_state VALUES('a','genre','g',1),('a','moodtheme','m',1),('b','genre','wrong',1),('ignored','genre','g',1);""")
            s.close()
            before = side.read_bytes(), bliss.read_bytes()
            r = module.audit(side, bliss)
            self.assertEqual(r['eligible_bliss_tracks'], 2)
            self.assertEqual(r['both_heads_structurally_matched'], 1)
            self.assertEqual(r['heads']['genre']['missing_or_unmatched'], 1)
            self.assertEqual(r['heads']['genre']['fingerprints']['g']['tracks'], 1)
            self.assertFalse(r['audio_bytes_verified'])
            self.assertEqual(before, (side.read_bytes(), bliss.read_bytes()))
            Path(str(side)+'-wal').touch()
            with self.assertRaises(ValueError):
                module.audit(side, bliss)

if __name__ == '__main__':
    unittest.main()
