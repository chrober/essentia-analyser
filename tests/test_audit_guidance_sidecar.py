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
            self.assertFalse(r['analysis_history_available'])
            self.assertEqual(r['heads']['genre']['matching_producing_attempt_tracks'], 0)
            self.assertEqual(r['heads']['genre']['unknown_or_unmatched_provenance_tracks'], 1)
            self.assertEqual(before, (side.read_bytes(), bliss.read_bytes()))
            with sqlite3.connect(side) as s:
                s.executescript("""ALTER TABLE feature_track_state ADD COLUMN modified_ns INTEGER;
                UPDATE feature_track_state SET modified_ns=42;
                CREATE TABLE analysis_runs(run_id INTEGER PRIMARY KEY,model_keys_json TEXT);
                CREATE TABLE analysis_attempts(attempt_id INTEGER PRIMARY KEY,run_id INTEGER,
                    track_file TEXT,outcome TEXT,audio_sha256 TEXT,file_size INTEGER,modified_ns INTEGER);
                CREATE TABLE feature_attempt_links(track_file TEXT,model_id TEXT,attempt_id INTEGER);
                INSERT INTO analysis_runs VALUES(1,'{"genre":"g","moodtheme":"m"}'),
                    (2,'{"genre":"g","moodtheme":"wrong"}');
                INSERT INTO analysis_attempts VALUES(1,1,'a','success',printf('%064d',0),1,42),
                    (2,2,'a','success',printf('%064d',0),1,42);
                INSERT INTO feature_attempt_links VALUES('a','genre',1),('a','moodtheme',2);""")
            s.close()
            before = side.read_bytes(), bliss.read_bytes()
            r = module.audit(side, bliss)
            self.assertTrue(r['analysis_history_available'])
            self.assertEqual(r['both_heads_structurally_matched'], 1)
            self.assertEqual(r['heads']['genre']['matching_producing_attempt_tracks'], 1)
            self.assertEqual(r['heads']['moodtheme']['matching_producing_attempt_tracks'], 0)
            self.assertEqual(r['both_heads_matching_producing_attempt'], 0)
            self.assertEqual(before, (side.read_bytes(), bliss.read_bytes()))
            with sqlite3.connect(side) as s:
                s.execute("UPDATE feature_attempt_links SET attempt_id=1 WHERE model_id='moodtheme'")
            s.close()
            self.assertEqual(module.audit(side, bliss)['both_heads_matching_producing_attempt'], 1)
            with sqlite3.connect(side) as s:
                s.execute("UPDATE analysis_attempts SET modified_ns=43 WHERE attempt_id=1")
            s.close()
            self.assertEqual(module.audit(side, bliss)['both_heads_matching_producing_attempt'], 0)
            with sqlite3.connect(side) as s:
                s.executescript("""CREATE TABLE feature_identity_reconciliations(
                    reconciliation_id INTEGER,producing_attempt_id INTEGER,model_id TEXT,model_key TEXT,
                    audio_sha256 TEXT,from_track TEXT,to_track TEXT,file_size INTEGER,
                    from_modified_ns INTEGER,to_modified_ns INTEGER,previous_id INTEGER);
                    INSERT INTO feature_identity_reconciliations VALUES
                    (1,1,'genre','g',printf('%064d',0),'a','renamed',1,43,50,NULL),
                    (2,1,'moodtheme','m',printf('%064d',0),'a','renamed',1,43,50,NULL),
                    (3,1,'genre','g',printf('%064d',0),'renamed','b',1,50,51,1),
                    (4,1,'moodtheme','m',printf('%064d',0),'renamed','b',1,50,51,2);
                    DELETE FROM feature_tracks WHERE track_file='b';
                    DELETE FROM feature_track_state WHERE track_file='b';
                    UPDATE feature_tracks SET track_file='b' WHERE track_file='a';
                    UPDATE feature_track_state SET track_file='b',modified_ns=51 WHERE track_file='a';
                    UPDATE feature_attempt_links SET track_file='b' WHERE track_file='a';""")
            s.close()
            with sqlite3.connect(side) as s:
                s.execute('PRAGMA user_version=4')
            s.close()
            r=module.audit(side,bliss)
            self.assertEqual(r['both_heads_matching_producing_attempt'],1)
            self.assertEqual(r['heads']['genre']['reconciled_producing_attempt_tracks'],1)
            with sqlite3.connect(side) as s:
                s.execute("UPDATE feature_identity_reconciliations SET previous_id=NULL WHERE reconciliation_id=3")
            s.close()
            self.assertEqual(module.audit(side,bliss)['both_heads_matching_producing_attempt'],0)
            Path(str(side)+'-wal').touch()
            with self.assertRaises(ValueError):
                module.audit(side, bliss)

if __name__ == '__main__':
    unittest.main()
