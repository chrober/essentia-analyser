import json
import hashlib
from contextlib import closing
from pathlib import Path
import sqlite3
import struct
import sys
import tempfile
import unittest

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'scripts'))
from compare_profile_parity_evidence import compare, digest, HEADS, PIPELINE, NATIVE_HASHES


# Use actual table/column names and v3 run recipe layout; no production data.
def fixture(path, candidate=False, drift=None, review_sources=None, all_warned=False, historical=False):
    with closing(sqlite3.connect(path)) as c, c:
        c.executescript('''
        PRAGMA user_version=3;
        CREATE TABLE feature_models(model_key TEXT PRIMARY KEY,embedding_model TEXT,
          classification_model TEXT,models_sha256_json TEXT,preprocessing_version TEXT,
          aggregation TEXT,classes_json TEXT,validated_against_essentia INTEGER);
        CREATE TABLE feature_tracks(track_file TEXT,model_id TEXT,capability TEXT,
          model_key TEXT,audio_sha256 TEXT,scores_f32_le BLOB,patches_analyzed INTEGER,
          PRIMARY KEY(track_file,model_id));
        CREATE TABLE feature_track_state(track_file TEXT,model_id TEXT,model_key TEXT,
          file_size INTEGER,modified_ns INTEGER,PRIMARY KEY(track_file,model_id));
        CREATE TABLE analysis_runs(run_id INTEGER PRIMARY KEY,model_keys_json TEXT,
          settings_json TEXT,executable_sha256 TEXT);
        CREATE TABLE analysis_attempts(attempt_id INTEGER PRIMARY KEY,run_id INTEGER,
          track_file TEXT,outcome TEXT,audio_sha256 TEXT,file_size INTEGER,modified_ns INTEGER,
          patches_analyzed INTEGER,sample_rate INTEGER,diagnostics_json TEXT);
        CREATE TABLE feature_attempt_links(track_file TEXT,model_id TEXT,attempt_id INTEGER,
          PRIMARY KEY(track_file,model_id));
        ''')
        worker='b'*64 if candidate else 'a'*64
        deployment='d'*64 if candidate else 'c'*64
        pre='experimental-streaming' if candidate else 'experimental-buffered'
        if review_sources is not None:
            pre='experimental-essentia-cpp-dsp-v1-decoder-guard-accept-' + ('patch-stream-v1-unvalidated' if candidate else 'v1-unvalidated')
        aggregation = 'arithmetic_mean_of_per_patch_sigmoid_scores' if historical else 'mean'
        order,keys={},{}
        for head,(_,dims) in HEADS.items():
            labels=sorted(['label-'+str(i) for i in range(dims-1)]+['Äther'])
            order[head]=list(reversed(labels))
            if drift=='label_order':
                order[head]=labels
            hashes={'encoder.onnx':'e'*64,head+'.onnx': 'f'*64 if drift!='model' else '0'*64,
                    'essentia_cpp_worker_binary_sha256':worker,
                    'essentia_cpp_native_deployment_manifest_sha256':deployment}
            fields=['encoder.onnx',head+'.onnx',hashes,pre,aggregation,labels,False]
            key=digest(fields)
            keys[head]=key
            c.execute('INSERT INTO feature_models VALUES (?,?,?,?,?,?,?,?)',
                      (key,fields[0],fields[1],json.dumps(hashes),pre,aggregation,json.dumps(labels),0))
        threads=2 if drift=='threads' else 1
        improvements=['native-patch-streaming-v1'] if candidate else []
        recipe=dict(recipe_version=1,pipeline_revision=PIPELINE,exact_model_keys=keys,
                    inference_label_order=order,effective_threads=threads,enabled_improvements=improvements,
                    recipe_key=digest([1,PIPELINE,keys,order,threads,improvements]))
        if drift=='recipe':
            recipe['recipe_key']='9'*64
        settings=dict(analysis_recipe=recipe,preprocessing_version=pre,decoder_warning_policy='accept',
                      native_worker_sha256=worker,native_deployment_sha256=deployment,threads=threads,
                      os='windows',arch='x86_64')
        if historical and not candidate:
            del settings['analysis_recipe']
            settings['model_profiles'] = [
                dict(model_id=head, model_key=keys[head], embedding_model='encoder.onnx',
                     classification_model=head+'.onnx',
                     models_sha256=json.loads(c.execute(
                         'SELECT models_sha256_json FROM feature_models WHERE model_key=?',
                         (keys[head],)).fetchone()[0]),
                     labels=order[head], aggregation=aggregation, output_type='sigmoid')
                for head in HEADS
            ]
        c.execute('INSERT INTO analysis_runs VALUES (1,?,?,?)',
                  (json.dumps(keys),json.dumps(settings),'1'*64 if candidate else '2'*64))
        for attempt,track in enumerate(['clean.mp3','warned.mp3'],1):
            audio=('3' if attempt==1 else '4')*64
            size=100
            if review_sources is not None:
                size=len(review_sources[track])
                audio=hashlib.sha256(review_sources[track]).hexdigest()
            if drift=='source': audio='5'*64
            patches=2051 if attempt==2 else 4
            if drift=='patches': patches+=1
            warning=int(attempt==2 or all_warned)
            diagnostics=dict(policy='accept',warning_count=warning,stderr_lines=warning,
                             warning_messages=['invalid packet'] if warning else [],other_stderr_messages=[])
            if drift=='recovery': diagnostics['recovery']={'method':'example'}
            if drift=='capture' and warning: diagnostics['warning_messages']=[]
            c.execute('INSERT INTO analysis_attempts VALUES (?,?,?,?,?,?,?,?,?,?)',
                      (attempt,1,track,'success',audio,size,42,patches,16000,json.dumps(diagnostics)))
            for head,(cap,dims) in HEADS.items():
                vector=struct.pack('<'+'f'*dims,*([0.25]*dims))
                if drift=='score' and head=='genre' and attempt==1:
                    vector=struct.pack('<f',0.5)+vector[4:]
                if drift=='signed_zero' and head=='genre' and attempt==1:
                    vector=struct.pack('<f',-0.0)+vector[4:]
                c.execute('INSERT INTO feature_tracks VALUES (?,?,?,?,?,?,?)',
                          (track,head,cap,keys[head],audio,vector,patches))
                c.execute('INSERT INTO feature_track_state VALUES (?,?,?,?,?)',
                          (track,head,keys[head],size,42))
                c.execute('INSERT INTO feature_attempt_links VALUES (?,?,?)',
                          (track,head,99 if drift=='link' else attempt))
        if drift=='extra_attempt':
            c.execute("INSERT INTO analysis_attempts VALUES (3,1,'bad.mp3','analysis_failed',NULL,100,42,NULL,NULL,NULL)")
        if drift=='head':
            c.execute("DELETE FROM feature_tracks WHERE model_id='genre' AND track_file='clean.mp3'")


class Tests(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        self.root=Path(self.tmp.name)
        self.old=self.root/'old.db'
        self.new=self.root/'new.db'
        fixture(self.old)
        self.manifest=self.root/'tracks.txt'
        self.manifest.write_text('clean.mp3\nwarned.mp3\n',encoding='utf-8')

    def tearDown(self):
        self.tmp.cleanup()

    def test_exact_and_no_admission(self):
        fixture(self.new,True)
        before=(self.old.read_bytes(),self.new.read_bytes())
        report=compare(self.old,self.new,self.manifest)
        self.assertEqual(report['status'],'EXACT_ON_COHORT')
        self.assertEqual(report['coverage'],{'clean':1,'warned':1,'long':1})
        self.assertEqual(report['heads']['genre']['compared_values'],174)
        self.assertFalse(report['admission_granted'])
        self.assertFalse(report['source_audio_rehashed'])
        self.assertEqual(before,(self.old.read_bytes(),self.new.read_bytes()))
        self.assertNotIn('clean.mp3',json.dumps(report))
        self.assertNotIn('warned.mp3',json.dumps(report))

    def test_v4_cohort_preserves_v3_evidence_contract(self):
        fixture(self.new,True)
        with closing(sqlite3.connect(self.new)) as conn, conn:
            conn.execute('PRAGMA user_version=4')
        self.assertEqual(compare(self.old,self.new,self.manifest)['status'],'EXACT_ON_COHORT')

    def test_score_drift(self):
        fixture(self.new,True,'score')
        report=compare(self.old,self.new,self.manifest)
        self.assertEqual(report['status'],'DIFFERENT_ON_COHORT')
        self.assertEqual(report['heads']['genre']['different_values'],1)
        self.assertEqual(report['heads']['genre']['max_abs_error'],0.25)

    def test_invalid_cohorts(self):
        for drift in ('source','patches','label_order','model','threads','recipe',
                      'recovery','capture','link','extra_attempt','head'):
            with self.subTest(drift=drift):
                self.new.unlink(missing_ok=True)
                fixture(self.new,True,drift)
                with self.assertRaises(ValueError):
                    compare(self.old,self.new,self.manifest)

    def test_both_omit_expected_track(self):
        fixture(self.new,True)
        self.manifest.write_text('clean.mp3\nwarned.mp3\nmissing.mp3\n',encoding='utf-8')
        with self.assertRaises(ValueError):
            compare(self.old,self.new,self.manifest)

    def test_same_file(self):
        with self.assertRaises(ValueError):
            compare(self.old,self.old,self.manifest)

    def test_companion_rejected(self):
        fixture(self.new,True)
        Path(str(self.new)+'-wal').touch()
        with self.assertRaises(ValueError):
            compare(self.old,self.new,self.manifest)


if __name__=='__main__':
    unittest.main()
