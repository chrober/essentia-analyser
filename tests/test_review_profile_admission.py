import copy
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from contextlib import closing
import sqlite3

from test_compare_profile_parity_evidence import fixture
from compare_profile_parity_evidence import file_hash, load_historical, HISTORICAL_SCHEMA
from prepare_historical_recipe_evidence import prepare_evidence
from review_profile_admission import prepare, verify, OBSERVED, ORDINARY, main, compile_runtime_policy, hash_source, source_stamp, bundle_policies


class AdmissionReview(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.music = self.root / 'cohort'
        self.music.mkdir()
        self.audio = {'clean.mp3': b'ordinary audio fixture', 'warned.mp3': b'long warned fixture'}
        for key, data in self.audio.items():
            (self.music / key).write_bytes(data)
        self.manifest = self.root / 'tracks.txt'
        self.manifest.write_text('clean.mp3\nwarned.mp3\n', encoding='utf-8')
        self.baseline, self.candidate = self.root / 'old.db', self.root / 'new.db'
        self.review = self.root / 'review.json'
        fixture(self.baseline, review_sources=self.audio)
        fixture(self.candidate, True, review_sources=self.audio)

    def tearDown(self):
        self.temp.cleanup()

    @property
    def inputs(self):
        return self.baseline, self.candidate, self.manifest, self.music

    def approved(self):
        template = prepare(*self.inputs)
        template.update(decision='approved', reviewer='Synthetic test reviewer',
                        rationale='Test contract only; fixture is not real audio evidence.',
                        limitations='No production admission. No universal equivalence.')
        template['scope_by_head']['genre'] = dict(kind=ORDINARY, rationale='Explicit test extrapolation')
        template['scope_by_head']['moodtheme'] = dict(kind=OBSERVED, rationale='Exact observed content only')
        return template

    def write(self, decision):
        self.review.write_text(json.dumps(decision, ensure_ascii=False), encoding='utf-8')
        return hashlib.sha256(self.review.read_bytes()).hexdigest()

    def check(self, decision):
        return verify(self.review, self.write(decision), *self.inputs)

    def test_historical_review_requires_original_raw_run_and_explicit_pins(self):
        self.baseline.unlink()
        self.candidate.unlink()
        fixture(self.baseline, review_sources=self.audio, historical=True)
        fixture(self.candidate, True, review_sources=self.audio, historical=True)
        scanner = self.root / 'old.exe'
        scanner.write_bytes(b'old scanner fixture')
        exe = file_hash(scanner)
        with closing(sqlite3.connect(self.baseline)) as c, c:
            c.execute('UPDATE analysis_runs SET executable_sha256=?', (exe,))
        pin = file_hash(self.baseline)
        before = self.baseline.read_bytes()
        historical = prepare_evidence(self.baseline, pin, scanner, exe, 'a'*40)
        self.assertEqual(historical['schema'], HISTORICAL_SCHEMA)
        self.assertEqual(len(historical['run_settings_sha256']), 1)
        self.assertEqual(self.baseline.read_bytes(), before)
        with self.assertRaisesRegex(ValueError, 'Library SHA-256 mismatch'):
            prepare_evidence(self.baseline, '0'*64, scanner, exe, 'a'*40)
        with self.assertRaisesRegex(ValueError, 'Missing/invalid original recipe'):
            prepare(*self.inputs)
        path = self.root / 'historical.json'
        path.write_text(json.dumps(historical), encoding='utf-8')
        self.assertEqual(load_historical(path, file_hash(path)), historical)
        with self.assertRaises(ValueError):
            load_historical(path, '0'*64)
        decision = prepare(*self.inputs, historical)
        decision.update(decision='approved', reviewer='Synthetic test only',
                        rationale='Explicit test historical contract',
                        limitations='No production admission')
        decision['scope_by_head'] = {h: dict(kind=ORDINARY, rationale='Fixture only')
                                     for h in ('genre', 'moodtheme')}
        review_pin = self.write(decision)
        policy = compile_runtime_policy(self.review, review_pin, *self.inputs, historical)
        self.assertEqual(policy['source']['historical'], historical)
        self.assertNotIn('historical', policy['target'])
        self.assertEqual(before, self.baseline.read_bytes())
        with closing(sqlite3.connect(self.baseline)) as c, c:
            c.execute("UPDATE analysis_runs SET settings_json=settings_json || ' '")
        with self.assertRaisesRegex(ValueError, 'Historical run is not bound'):
            compile_runtime_policy(self.review, review_pin, *self.inputs, historical)

    def test_explicit_review_binds_exact_pair_and_preserves_every_input(self):
        inputs = [self.baseline, self.candidate, self.manifest, *self.music.iterdir()]
        before = [p.read_bytes() for p in inputs]
        decision = self.approved()
        self.assertEqual(decision['binding']['distinct_ordinary_clean_content'], 1)
        self.assertEqual(len(decision['binding']['observed_content']), 2)
        self.assertTrue(decision['binding']['source_audio_rehashed'])
        self.assertFalse(decision['binding']['evidence']['source_audio_rehashed'])
        result = self.check(decision)
        self.assertEqual(result['status'], 'REVIEWED_DECISION_VERIFIED')
        self.assertFalse(result['admission_granted'])
        self.assertFalse(result['runtime_activation'])
        for head in ('genre', 'moodtheme'):
            self.assertEqual(result['heads'][head]['source_model_key'],
                             decision['binding']['evidence']['baseline']['identity']['keys'][head])
            self.assertEqual(result['heads'][head]['target_model_key'],
                             decision['binding']['evidence']['candidate']['identity']['keys'][head])
        self.assertEqual(result['heads']['genre']['scope'], ORDINARY)
        self.assertEqual(result['heads']['moodtheme']['scope'], OBSERVED)
        self.assertEqual(before, [p.read_bytes() for p in inputs])
        self.assertNotIn('clean.mp3', json.dumps(decision))
        self.assertNotIn('warned.mp3', json.dumps(decision))

    def test_pending_rejected_unknown_scope_empty_review_refused(self):
        pending = prepare(*self.inputs)
        self.assertEqual(pending['decision'], 'pending')
        self.assertEqual(pending['scope_by_head'], {'genre': None, 'moodtheme': None})
        approved = self.approved()
        cases = [pending]
        for field, value in [('decision', 'rejected'), ('reviewer', ''),
                             ('rationale', ' '), ('limitations', ''), ('schema', 'v99')]:
            cases.append(dict(approved, **{field: value}))
        cases.append(dict(approved, unexpected=True))
        cases.append(dict(approved, scope_by_head={'genre': None, 'moodtheme': None}))
        cases.append(dict(approved, scope_by_head={'genre': {'kind': 'anything', 'rationale': 'no'},
                                                   'moodtheme': None}))
        for case in cases:
            with self.subTest(case=case.get('decision')):
                with self.assertRaises(ValueError):
                    self.check(case)

    def test_trust_pin_is_not_derived_from_untrusted_file(self):
        decision = self.approved()
        original_pin = self.write(decision)
        decision['reviewer'] = 'Changed assertion'
        self.write(decision)
        with self.assertRaisesRegex(ValueError, 'trusted SHA-256 pin'):
            verify(self.review, original_pin, *self.inputs)
        with self.assertRaises(ValueError):
            verify(self.review, '', *self.inputs)

    def test_recomputed_evidence_rejects_re_pinned_tampering(self):
        decision = self.approved()
        for field in ('direction', 'evidence_sha256', 'source_audio_rehashed',
                      'observed_content', 'scope_contract'):
            modified = copy.deepcopy(decision)
            modified['binding'][field] = 'tampered'
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, 'binding differs'):
                self.check(modified)
        modified = copy.deepcopy(decision)
        modified['binding']['evidence']['candidate']['identity']['keys']['genre'] = '0'*64
        with self.assertRaisesRegex(ValueError, 'binding differs'):
            self.check(modified)

    def test_handle_based_stamp_checks_are_independent_and_fail_closed(self):
        path = self.music / 'clean.mp3'
        size = len(self.audio['clean.mp3'])
        initial = source_stamp(path)
        # No path-stat timestamp is consulted during byte verification.
        with patch.object(Path, 'stat', side_effect=AssertionError('path stat not needed')):
            digest, stamp = hash_source(path, size)
        self.assertEqual(stamp, initial)
        self.assertEqual(digest, hashlib.sha256(self.audio['clean.mp3']).hexdigest())
        # A different identity or timestamp from a new path handle still fails.
        changed = initial[:-1] + (initial[-1] + 1,)
        with patch('review_profile_admission.source_stamp', side_effect=[initial, changed]):
            with self.assertRaisesRegex(ValueError, 'Source changed after hash'):
                hash_source(path, size)

    def test_mutated_source_even_same_size_refused(self):
        decision = self.approved()
        (self.music / 'clean.mp3').write_bytes(b'x' * len(self.audio['clean.mp3']))
        # Windows can detect an unsettled write via the before/handle stat
        # check instead of the subsequent digest comparison. Either is a
        # fail-closed rejection of the changed source; never weaken the guard.
        with self.assertRaisesRegex(ValueError, 'audio hash differs|Source changed (before|during|after) hash'):
            self.check(decision)

    def test_changed_cohort_database_and_reverse_direction_refused(self):
        decision = self.approved()
        with self.assertRaisesRegex(ValueError, 'directional transition'):
            prepare(self.candidate, self.baseline, self.manifest, self.music)
        with closing(sqlite3.connect(self.candidate)) as c, c:
            c.execute("UPDATE feature_tracks SET scores_f32_le=zeroblob(348) WHERE model_id='genre'")
        with self.assertRaisesRegex(ValueError, 'Exact parity required'):
            self.check(decision)

    def test_ordinary_scope_needs_clean_ordinary_evidence(self):
        self.baseline.unlink()
        self.candidate.unlink()
        fixture(self.baseline, review_sources=self.audio, all_warned=True)
        fixture(self.candidate, True, review_sources=self.audio, all_warned=True)
        decision = self.approved()
        self.assertEqual(decision['binding']['distinct_ordinary_clean_content'], 0)
        with self.assertRaisesRegex(ValueError, 'No ordinary clean'):
            self.check(decision)
        decision['scope_by_head']['genre']['kind'] = OBSERVED
        self.assertEqual(self.check(decision)['heads']['genre']['scope'], OBSERVED)

    def test_unknown_preprocessing_is_not_reviewable(self):
        self.baseline.unlink()
        self.candidate.unlink()
        fixture(self.baseline)
        fixture(self.candidate, True)
        with self.assertRaisesRegex(ValueError, 'Unknown/unguarded preprocessing'):
            prepare(*self.inputs)

    def test_duplicate_json_fields_and_nonfinite_numbers_refused(self):
        for raw in (b'{"schema":"one","schema":"two"}', b'{"value":NaN}'):
            self.review.write_bytes(raw)
            with self.assertRaises(ValueError):
                verify(self.review, hashlib.sha256(raw).hexdigest(), *self.inputs)

    def test_runtime_policy_compiler_requires_both_heads_and_exclusive_output(self):
        decision = self.approved()
        pin = self.write(decision)
        policy = compile_runtime_policy(self.review, pin, *self.inputs)
        self.assertEqual(policy['schema'], 'essentia-runtime-admission-policy-v1')
        self.assertEqual(policy['review_sha256'], pin)
        self.assertEqual(policy['source'], decision['binding']['evidence']['baseline'])
        self.assertEqual(policy['target'], decision['binding']['evidence']['candidate'])
        self.assertEqual(policy['scopes'], {'genre': ORDINARY, 'moodtheme': OBSERVED})
        self.assertEqual(policy['observed_content'], decision['binding']['observed_content'])
        out = self.root / 'policy.json'
        args = ['verify', '--baseline', str(self.baseline), '--candidate', str(self.candidate),
                '--manifest', str(self.manifest), '--source-root', str(self.music),
                '--review', str(self.review), '--expected-review-sha256', pin, '--policy-output', str(out)]
        self.assertEqual(main(args), 0)
        self.assertEqual(json.loads(out.read_text(encoding='utf-8')), policy)
        before = out.read_bytes()
        self.assertEqual(main(args), 1)
        self.assertEqual(before, out.read_bytes())
        decision['scope_by_head']['genre'] = None
        with self.assertRaisesRegex(ValueError, 'both genre and moodtheme'):
            compile_runtime_policy(self.review, self.write(decision), *self.inputs)

    def test_bundle_preserves_independent_policy_bytes_and_requires_common_target(self):
        p = compile_runtime_policy(self.review, self.write(self.approved()), *self.inputs)
        q = copy.deepcopy(p)
        q['source']['identity']['executable_sha256'] = '8' * 64
        q['target']['sha256'] = '9' * 64
        first, second = self.root / 'one.json', self.root / 'two.json'
        def write(path, policy):
            raw = json.dumps(policy, ensure_ascii=False).encode('utf-8')
            path.write_bytes(raw)
            return hashlib.sha256(raw).hexdigest()
        pin1, pin2 = write(first, p), write(second, q)
        members = [(first, pin1), (second, pin2)]
        bundle = bundle_policies(members)
        self.assertEqual(bundle['schema'], 'essentia-runtime-admission-bundle-v1')
        for (path, pin), embedded in zip(members, bundle['policies']):
            self.assertEqual(embedded['json'].encode('utf-8'), path.read_bytes())
            self.assertEqual(embedded['sha256'], pin)
        out = self.root / 'bundle.json'
        args = ['bundle', '--member', str(first), pin1, '--member', str(second), pin2,
                '--source-root', str(self.music), '--output', str(out)]
        self.assertEqual(main(args), 0)
        self.assertEqual(json.loads(out.read_text(encoding='utf-8')), bundle)
        self.assertEqual(main(args), 1)
        with self.assertRaisesRegex(ValueError, 'trusted SHA-256 mismatch'):
            bundle_policies([(first, pin1), (second, '0'*64)])
        with self.assertRaisesRegex(ValueError, 'Duplicate'):
            bundle_policies([(first, pin1), (first, pin1)])
        q['target']['identity']['executable_sha256'] = '7'*64
        with self.assertRaisesRegex(ValueError, 'same exact target'):
            bundle_policies([(first, pin1), (second, write(second, q))])
        q = copy.deepcopy(p)
        q['review_sha256'] = '6'*64
        with self.assertRaisesRegex(ValueError, 'Duplicate'):
            bundle_policies([(first, pin1), (second, write(second, q))])

    def test_cli_writes_new_pending_template_only_outside_audio_root(self):
        args = ['prepare', '--baseline', str(self.baseline), '--candidate', str(self.candidate),
                '--manifest', str(self.manifest), '--source-root', str(self.music)]
        self.assertEqual(main(args + ['--output', str(self.review)]), 0)
        before = self.review.read_bytes()
        self.assertEqual(json.loads(before)['decision'], 'pending')
        self.assertEqual(main(args + ['--output', str(self.review)]), 1)
        self.assertEqual(before, self.review.read_bytes())
        forbidden = self.music / 'review.json'
        self.assertEqual(main(args + ['--output', str(forbidden)]), 1)
        self.assertFalse(forbidden.exists())


if __name__ == '__main__':
    unittest.main()
