#!/usr/bin/env python3
"""Offline acceptance decisions: python3 -I scripts/mixed_review_test.py."""

import contextlib
import io
import json
import os
import signal
import stat
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path
from types import SimpleNamespace

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import mixed_review as trial  # noqa: E402


ARGS = SimpleNamespace(claude_account='author', reviewer_account='review',
                       reviewer_model='openai-codex/gpt-review-test', author_model='claude-opus-5-5')


def providers(anthropic='author', reviewer=('openai-codex', 'review')):
    return [{'provider': 'anthropic', 'account': anthropic, 'accounts': [anthropic]},
            {'provider': reviewer[0], 'account': reviewer[1], 'accounts': [reviewer[1]]}]


def check(stage, name, run):
    return {'id': run, 'stage': stage, 'state': 'passed', 'finished_at': 7,
            'results': [{'name': name, 'required': True, 'outcome': 'passed'}]}


def review(version, verdict):
    return {'version': version, 'verdict': verdict, 'reviewer': trial.REVIEWER, 'kept_from': None}


def pending():
    return {
        'summary': {'id': 'P-8', 'task': 'T-3', 'author': trial.AUTHOR, 'state': 'open',
                    'conflicted': False, 'checks_failed': False, 'human_approval': 'not_required',
                    'changes_checks_file': False, 'review_claim': None, 'current_version': 1,
                    'turn': 'with_reviewer'},
        'versions': [{'version': 1, 'created_by': trial.AUTHOR}],
        'files': [{'path': 'export.py', 'previous_path': None}],
        'main_task': False, 'review_plan': None, 'update_run': None, 'reviews': [],
        'checks': [check('proposal', 'export', 'cr-3')],
    }


def revised():
    detail = pending()
    detail['summary'].update(current_version=2, review_claim=trial.REVIEWER)
    detail['versions'].append({'version': 2, 'created_by': trial.AUTHOR})
    detail['reviews'].append(review(1, 'request_changes'))
    detail['checks'] = [check('proposal', 'export', 'cr-4')]
    return detail


def integrated():
    detail = revised()
    detail['summary'].update(state='integrated', turn=None, review_claim=None)
    detail['task_status'] = 'done'
    detail['reviews'].append(review(2, 'approve'))
    detail['checks'].append(check('integration', 'continuations', 'cr-5')
                            | {'proposal': 'P-8', 'version': 2, 'batch': None})
    return detail


class Decisions(unittest.TestCase):
    def test_dispatch_once_and_leave_new_versions_to_the_same_reviewer(self):
        detail = pending()
        self.assertEqual(trial.decision(detail, 'T-3', 'P-8', False), 'dispatch')
        self.assertEqual(trial.decision(detail, 'T-3', 'P-8', True), 'wait')
        detail['reviews'].append(review(1, 'request_changes'))
        detail['summary']['turn'] = 'with_author'
        self.assertEqual(trial.decision(detail, 'T-3', 'P-8', True), 'wait')
        self.assertEqual(trial.decision(revised(), 'T-3', 'P-8', True), 'wait')
        corrected = revised()
        corrected['reviews'].append(review(2, 'approve'))
        self.assertEqual(trial.decision(corrected, 'T-3', 'P-8', True), 'wait')
        self.assertEqual(trial.decision(integrated(), 'T-3', 'P-8', True), 'integrated')

    def test_a_reviewer_fix_of_v1_integrates_on_its_approval_alone(self):
        detail = pending()
        detail['summary'].update(current_version=2, review_claim=trial.REVIEWER)
        detail['versions'].append({'version': 2, 'created_by': trial.REVIEWER})
        detail['checks'] = [check('proposal', 'export', 'cr-4')]
        self.assertEqual(trial.decision(detail, 'T-3', 'P-8', True), 'wait')
        detail['reviews'].append(review(2, 'approve'))
        self.assertEqual(trial.decision(detail, 'T-3', 'P-8', True), 'wait')
        detail['summary'].update(state='integrated', turn=None, review_claim=None)
        detail['task_status'] = 'done'
        detail['checks'].append(check('integration', 'continuations', 'cr-5')
                                | {'proposal': 'P-8', 'version': 2, 'batch': None})
        self.assertEqual(trial.decision(detail, 'T-3', 'P-8', True), 'integrated')
        for change in [{'created_by': 'someone'}, {'created_by': trial.REVIEWER, 'version': 3}]:
            other = pending()
            other['summary'].update(current_version=2, review_claim=trial.REVIEWER)
            other['versions'].append({'version': 2, 'created_by': trial.REVIEWER} | change)
            with self.subTest(change=change), self.assertRaises(trial.Stop):
                trial.decision(other, 'T-3', 'P-8', True)
        requested = pending()
        requested['summary'].update(current_version=2, review_claim=trial.REVIEWER)
        requested['versions'].append({'version': 2, 'created_by': trial.REVIEWER})
        requested['reviews'].append(review(1, 'request_changes'))
        with self.assertRaises(trial.Stop):
            trial.decision(requested, 'T-3', 'P-8', True)

    def test_claude_codes_dated_release_of_an_alias_is_the_planned_model(self):
        self.assertTrue(trial.recorded('claude-haiku-4-5-20251001', 'claude-haiku-4-5'))
        self.assertTrue(trial.recorded('claude-haiku-4-5', 'claude-haiku-4-5'))
        self.assertTrue(trial.recorded('gpt-6-luna', 'openai-codex/gpt-6-luna'))
        for row, planned in [('claude-haiku-4-5-x', 'claude-haiku-4-5'),
                             ('claude-haiku-4-5-20251001', 'claude-haiku-4'),
                             ('claude-sonnet-5-5-20251001', 'claude-haiku-4-5'),
                             ('gpt-6-luna-20251001', 'openai-codex/gpt-6-luna'), (None, 'claude-haiku-4-5')]:
            with self.subTest(row=row, planned=planned):
                self.assertFalse(trial.recorded(row, planned))

    def test_do_not_dispatch_on_a_claim_human_gate_or_update_in_flight(self):
        for field, value in [('review_claim', 'someone'), ('human_approval', 'waiting'),
                             ('turn', 'with_author'), ('task', 'T-4'), ('author', 'someone')]:
            detail = pending()
            detail['summary'][field] = value
            with self.subTest(field=field), self.assertRaises(trial.Stop):
                trial.decision(detail, 'T-3', 'P-8', False)
        detail = pending()
        detail['update_run'] = {'run': 'cr-5'}
        with self.assertRaises(trial.Stop):
            trial.decision(detail, 'T-3', 'P-8', False)

    def test_v1_approval_or_duplicate_verdict_is_not_acceptance(self):
        detail = pending()
        detail['reviews'] = [review(1, 'approve')]
        with self.assertRaises(trial.Stop):
            trial.decision(detail, 'T-3', 'P-8', True)
        detail = integrated()
        detail['reviews'].append(review(2, 'approve'))
        with self.assertRaises(trial.Stop):
            trial.decision(detail, 'T-3', 'P-8', True)

    def test_no_credit_for_stale_check_or_substituted_author_or_review(self):
        for key, changed in [('checks', {'version': 1}), ('checks', {'state': 'failed'}),
                             ('checks', {'proposal': 'P-7'}), ('checks', {'results': []}),
                             ('versions', {'created_by': 'human:other'}), ('reviews', {'version': 1}),
                             ('reviews', {'reviewer': 'replacement'}), ('reviews', {'kept_from': 1})]:
            detail = integrated()
            detail[key][-1].update(changed)
            with self.subTest(change=changed), self.assertRaises(trial.Stop):
                trial.decision(detail, 'T-3', 'P-8', True)

    def test_wrong_launch_account_advisor_or_model_cannot_earn_credit(self):
        args = ARGS
        view = {'pause': {'paused_since': None}, 'main_supervised': False, 'queue': [],
                'roles': [{'role': role, 'runtime': runtime, 'model': model}
                          for role, (_, runtime, model) in trial.routes(args).items()],
                'providers': providers()}
        worker = {'role': 'task_worker', 'name': trial.AUTHOR, 'tasks': ['T-3'],
                  'started_by': 'build-dispatch', 'model': 'claude-opus-5-5', 'state': 'working',
                  'failed_turns': 0, 'waits_for': None, 'model_unreachable': False,
                  'route': {'model': 'claude-opus-5-5', 'runtime': 'claude', 'account': 'author'}}
        view['workers'] = [worker]
        self.assertIn('task_worker', trial.workers(view, args, 'T-3', None))
        view['workers'] = [worker | {'model': 'claude-opus-5-5-20260101'}]
        self.assertIn('task_worker', trial.workers(view, args, 'T-3', None))
        for change in [{'account': 'default'}, {'advisor': 'other'}, {'runtime': 'omp'}]:
            view['workers'] = [worker | {'route': worker['route'] | change}]
            with self.subTest(change=change), self.assertRaises(trial.Stop):
                trial.workers(view, args, 'T-3', None)
        view['workers'] = [worker | {'model': 'stub'}]
        with self.assertRaises(trial.Stop):
            trial.workers(view, args, 'T-3', None)

    def test_unavailable_cost_is_not_zero_and_dispatchers_never_inflate_usage(self):
        row = {'worker': trial.REVIEWER, 'phase': 'review', 'turns': 1, 'interrupted': 1,
               'proposal_version': 2, 'runtime': 'omp', 'model': 'private', 'cost_reports': 0,
               'cost_micro_usd': None, 'token_reports': 1, 'advisor': None, 'subagent': None,
               'call_reports': 0, 'model_calls': None,
               'tokens': {'input': 80, 'output': 10, 'cache_read': 0, 'cache_write': 0}}
        dispatcher = row | {'worker': 'review-dispatch', 'cost_micro_usd': 100, 'cost_reports': 1}
        result = trial.usage({'measurements': [dispatcher, row]}, ARGS)
        self.assertEqual(set(result), {trial.REVIEWER, trial.AUTHOR})
        measured, = result[trial.REVIEWER]
        self.assertEqual(measured['tokens']['input'], 80)
        self.assertIsNone(measured['equivalent_micro_usd'])
        self.assertNotIn('private', json.dumps(result))
        reported, = trial.usage({'measurements': [row | {'cost_reports': 1, 'cost_micro_usd': 0}]}, ARGS)[trial.REVIEWER]
        self.assertEqual(reported['equivalent_micro_usd'], 0)

    def test_the_reviewer_model_is_the_operators_choice_and_never_a_default(self):
        reviewer = {'role': 'reviewer', 'name': trial.REVIEWER, 'proposals': ['P-8'],
                    'started_by': 'review-dispatch', 'model': 'gpt-review-test', 'state': 'working',
                    'failed_turns': 0, 'waits_for': None, 'model_unreachable': False,
                    'route': {'model': 'openai-codex/gpt-review-test', 'runtime': 'omp', 'account': 'review'}}
        view = {'pause': {'paused_since': None}, 'main_supervised': False, 'queue': [],
                'roles': [{'role': role, 'runtime': runtime, 'model': model}
                          for role, (_, runtime, model) in trial.routes(ARGS).items()],
                'providers': providers(),
                'workers': [reviewer]}
        self.assertIn('reviewer', trial.workers(view, ARGS, 'T-3', 'P-8'))
        self.assertIn('model = "openai-codex/gpt-review-test"', trial.config(ARGS))
        other = SimpleNamespace(**vars(ARGS) | {'reviewer_model': 'openai-codex/gpt-other'})
        with self.assertRaises(trial.Stop):
            trial.workers(view, other, 'T-3', 'P-8')
        for model in ['', 'gpt-review-test', 'openai-codex/', 'openai-codex/a b', 'Anthropic/claude']:
            with self.subTest(model=model), self.assertRaises(trial.Stop):
                trial.routes(SimpleNamespace(reviewer_model=model, author_model='claude-opus-5-5'))
        for model in ['', 'opus', 'anthropic/claude-opus-5-5', 'claude-opus 5', 'Claude-opus-5-5']:
            with self.subTest(author_model=model), self.assertRaises(trial.Stop):
                trial.routes(SimpleNamespace(reviewer_model=ARGS.reviewer_model, author_model=model))
        row = {'worker': trial.REVIEWER, 'phase': 'review', 'turns': 1, 'interrupted': 0,
               'proposal_version': 1, 'runtime': 'omp', 'model': 'gpt-review-test', 'cost_reports': 0,
               'cost_micro_usd': None, 'token_reports': 0, 'advisor': None, 'subagent': None,
               'call_reports': 0, 'model_calls': None}
        measured, = trial.usage({'measurements': [row]}, ARGS)[trial.REVIEWER]
        self.assertEqual(measured['recorded_model'], 'gpt-review-test')
        measured, = trial.usage({'measurements': [row]}, other)[trial.REVIEWER]
        self.assertEqual(measured['recorded_model'], 'other')


    def test_a_reviewer_on_anthropic_shares_the_authors_default_login(self):
        args = SimpleNamespace(claude_account='default', reviewer_account='default',
                               reviewer_model='anthropic/claude-opus-5-5', author_model='claude-sonnet-5-5')
        text = trial.config(args)
        self.assertNotIn('account =', text)
        self.assertNotIn('[accounts]', text)
        self.assertIn('model = "anthropic/claude-opus-5-5"', text)
        self.assertIn('[roles.task_worker]\nruntime = "claude"\nmodel = "claude-sonnet-5-5"\n', text)
        self.assertIn('[accounts]\n"openai-codex" = "review"\n', trial.config(ARGS))
        for changed in [{'claude_account': 'author'}, {'reviewer_account': 'review'},
                        {'claude_account': 'system-default'}]:
            with self.subTest(changed=changed), self.assertRaises(trial.Stop):
                trial.config(SimpleNamespace(**vars(args) | changed))
        reviewer = {'role': 'reviewer', 'name': trial.REVIEWER, 'proposals': ['P-8'],
                    'started_by': 'review-dispatch', 'model': 'claude-opus-5-5', 'state': 'working',
                    'failed_turns': 0, 'waits_for': None, 'model_unreachable': False,
                    'route': {'model': 'anthropic/claude-opus-5-5', 'runtime': 'omp', 'account': 'default'}}
        view = {'pause': {'paused_since': None}, 'main_supervised': False, 'queue': [],
                'roles': [{'role': role, 'runtime': runtime, 'model': model}
                          for role, (_, runtime, model) in trial.routes(args).items()],
                'providers': [{'provider': 'anthropic', 'account': 'default', 'accounts': ['default']}],
                'workers': [reviewer]}
        self.assertIn('reviewer', trial.workers(view, args, 'T-3', 'P-8'))

    def test_an_omp_builder_works_with_a_claude_code_reviewer_on_one_default_login(self):
        args = SimpleNamespace(builder_runtime='omp', builder_model='anthropic/claude-haiku-4-5',
                               builder_account='default', claude_account='default',
                               reviewer_model='claude-haiku-4-5', author_model=None, reviewer_account=None)
        text = trial.config(args)
        self.assertIn('[roles.task_worker]\nruntime = "omp"\nmodel = "anthropic/claude-haiku-4-5"\n', text)
        self.assertIn('[roles.reviewer]\nruntime = "claude"\nmodel = "claude-haiku-4-5"\nmcp = ["fold"]\n', text)
        self.assertNotIn('account =', text)
        for changed in [{'builder_account': 'work'}, {'claude_account': 'work'}]:
            with self.subTest(changed=changed), self.assertRaises(trial.Stop):
                trial.config(SimpleNamespace(**vars(args) | changed))
        for changed, reason in [({'builder_model': 'claude-haiku-4-5'}, 'invalid_builder_model'),
                                ({'reviewer_model': 'anthropic/claude-haiku-4-5'}, 'invalid_reviewer_model')]:
            with self.subTest(changed=changed), self.assertRaisesRegex(trial.Stop, reason):
                trial.routes(SimpleNamespace(**vars(args) | changed))
        builder = {'role': 'task_worker', 'name': trial.AUTHOR, 'tasks': ['T-3'],
                   'started_by': 'build-dispatch', 'model': 'claude-haiku-4-5', 'state': 'working',
                   'failed_turns': 0, 'waits_for': None, 'model_unreachable': False,
                   'route': {'model': 'anthropic/claude-haiku-4-5', 'runtime': 'omp', 'account': 'default'}}
        reviewer = {'role': 'reviewer', 'name': trial.REVIEWER, 'proposals': ['P-8'],
                    'started_by': 'review-dispatch', 'model': 'claude-haiku-4-5', 'state': 'working',
                    'failed_turns': 0, 'waits_for': None, 'model_unreachable': False,
                    'route': {'model': 'claude-haiku-4-5', 'runtime': 'claude', 'account': 'default'}}
        view = {'pause': {'paused_since': None}, 'main_supervised': False, 'queue': [],
                'roles': [{'role': role, 'runtime': runtime, 'model': model}
                          for role, (_, runtime, model) in trial.routes(args).items()],
                'providers': [{'provider': 'anthropic', 'account': 'default', 'accounts': ['default']}],
                'workers': [builder, reviewer]}
        self.assertEqual(set(trial.workers(view, args, 'T-3', 'P-8')), {'task_worker', 'reviewer'})
        for row, change in [(0, {'runtime': 'claude'}), (1, {'runtime': 'omp'}), (0, {'model': 'anthropic/other'})]:
            changed = [dict(w) for w in view['workers']]
            changed[row]['route'] = changed[row]['route'] | change
            with self.subTest(row=row, change=change), self.assertRaises(trial.Stop):
                trial.workers(view | {'workers': changed}, args, 'T-3', 'P-8')
        measured = {'worker': trial.AUTHOR, 'phase': 'build', 'turns': 1, 'interrupted': 0,
                    'proposal_version': None, 'runtime': 'omp', 'model': 'claude-haiku-4-5', 'cost_reports': 1,
                    'cost_micro_usd': 900, 'token_reports': 1, 'advisor': None, 'subagent': None,
                    'call_reports': 0, 'model_calls': None,
                    'tokens': {'input': 80, 'output': 10, 'cache_read': 0, 'cache_write': 0}}
        entry, = trial.usage({'measurements': [measured]}, args)[trial.AUTHOR]
        self.assertEqual((entry['recorded_model'], entry['runtime'], entry['model_calls']),
                         ('claude-haiku-4-5', 'omp', None))

    def test_a_smoke_run_integrates_its_first_approved_version_and_only_its_one_file(self):
        kind = trial.EXERCISES['smoke']
        detail = integrated()
        detail['summary']['current_version'] = 1
        detail['versions'] = detail['versions'][:1]
        detail['files'] = [{'path': 'notes.txt', 'previous_path': None}]
        detail['reviews'] = [review(1, 'approve')]
        detail['checks'] = [check('proposal', 'notes', 'cr-3'),
                            check('integration', 'notes-merged', 'cr-4') | {'proposal': 'P-8', 'version': 1, 'batch': None}]
        self.assertEqual(trial.decision(detail, 'T-3', 'P-8', True, kind), 'integrated')
        with self.assertRaises(trial.Stop):
            trial.decision(detail, 'T-3', 'P-8', True)
        for change in [{'files': [{'path': 'notes.txt', 'previous_path': None}, {'path': 'x.py', 'previous_path': None}]},
                       {'reviews': [review(1, 'approve'), review(1, 'approve')]},
                       {'checks': detail['checks'][1:]}]:
            with self.subTest(change=change), self.assertRaises(trial.Stop):
                trial.decision(detail | change, 'T-3', 'P-8', True, kind)
        corrected = integrated()
        corrected['files'] = detail['files']
        corrected['checks'] = [check('proposal', 'notes', 'cr-3'),
                               check('integration', 'notes-merged', 'cr-4') | {'proposal': 'P-8', 'version': 2, 'batch': None}]
        self.assertEqual(trial.decision(corrected, 'T-3', 'P-8', True, kind), 'integrated')

    def test_the_spend_cap_counts_only_priced_turns_of_the_two_workers(self):
        def row(worker, cost, reports=1, turns=1):
            return {'worker': worker, 'turns': turns, 'interrupted': 0, 'cost_reports': reports,
                    'cost_micro_usd': cost if reports else None}
        rows = [row(trial.AUTHOR, 400_000), row(trial.REVIEWER, 250_000), row('build-dispatch', 9_000_000)]
        self.assertEqual(trial.spend({'measurements': rows}), 650_000)
        with self.assertRaisesRegex(trial.Stop, 'cost_unknown'):
            trial.spend({'measurements': rows + [row(trial.AUTHOR, None, reports=0)]})
        self.assertEqual(trial.spend({'measurements': [row(trial.AUTHOR, None, reports=0, turns=0)]}), 0)
        self.assertEqual(trial.cap(SimpleNamespace(max_usd=0.5)), 500_000)
        for value in [0.0, -1.0, 21.0, 1]:
            with self.subTest(value=value), self.assertRaises(trial.Stop):
                trial.cap(SimpleNamespace(max_usd=value))

    def test_a_cap_that_cannot_hold_stops_the_run_before_any_request(self):
        def refuse(*_):
            raise AssertionError('no request before the cap is checked')

        # main() sets these for the run; the test process keeps its own.
        for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGALRM):
            self.addCleanup(signal.signal, sig, signal.getsignal(sig))
        for value in ['25', 'nan', 'inf', '0']:
            argv = ['mixed_review.py', '/nonexistent/project', '--fld', '/nonexistent/fld',
                    '--socket', '/nonexistent/fold.sock', '--omp', '/nonexistent/omp',
                    '--claude-account', 'default', '--reviewer-account', 'default',
                    '--reviewer-model', 'openai-codex/gpt-review-test', '--author-model', 'claude-opus-5-5',
                    '--max-usd', value, '--watchdog-fd', '-1']
            out = io.StringIO()
            with (self.subTest(value=value), unittest.mock.patch.object(sys, 'argv', argv),
                  unittest.mock.patch.object(trial.Daemon, 'request', refuse),
                  unittest.mock.patch.object(trial, 'Watchdog', refuse),
                  contextlib.redirect_stdout(out)):
                self.assertEqual(trial.main(), 1)
                self.assertEqual(json.loads(out.getvalue())['reason'], 'invalid_spend_cap')

    def test_only_the_builder_is_asked_to_call_the_tool_it_is_not_offered(self):
        class Api:
            def request(self, path, body=None):
                assert path == '/workers', path

        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()):
            scripts = Path(folder)
            trial.dispatch(Api(), scripts, 'task_worker', 'T-3', probe=True)
            trial.dispatch(Api(), scripts, 'reviewer', 'P-8', probe=True)
            sent = {name: json.loads((scripts / f'{name}.json').read_text())['turns'][0]['steps'][0]['call']['arguments']
                    for name in ('build-dispatch', 'review-dispatch')}
        self.assertEqual(sent['build-dispatch']['instructions'], trial.UNKNOWN_TOOL)
        self.assertNotIn('instructions', sent['review-dispatch'])

    def test_the_evidence_names_the_fld_claude_code_and_omp_of_the_run(self):
        class Api:
            def __init__(self, environment):
                self.environment = environment

            def request(self, path, body=None):
                assert path == '/worker-environment' and body is None, path
                return self.environment

        with tempfile.TemporaryDirectory() as folder:
            omp = Path(folder) / 'omp'
            omp.write_text('#!/bin/sh\nprintf "omp/19.8.2\\n"\n')
            omp.chmod(stat.S_IRWXU)
            args = SimpleNamespace(omp=omp)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                trial.tools(Api({'version': '2.1.360', 'launch_version': '2.1.352'}), args, {'version': '0.13.0'})
            line = json.loads(out.getvalue())
            self.assertEqual({k: v for k, v in line.items() if k != 'at_ms'},
                             {'event': 'tools', 'fld': '0.13.0', 'claude_code': '2.1.360',
                              'claude_code_launch': '2.1.352', 'omp': '19.8.2'})
            with contextlib.redirect_stdout(io.StringIO()):
                trial.tools(Api({'version': None, 'launch_version': None}), args, {'version': '0.13.0'})
            for environment, daemon in [({'version': '/home/ana/claude', 'launch_version': None}, {'version': '0.13.0'}),
                                        ({'version': None, 'launch_version': None}, {'version': '0.13.0-dev'})]:
                with self.subTest(environment=environment, daemon=daemon), self.assertRaises(trial.Stop):
                    trial.tools(Api(environment), args, daemon)
        for output in [b'omp/19.8.2', b'omp/19.8.2-beta\n', b'19.8.2\n', b'omp/19.8.2\nextra\n']:
            with self.subTest(output=output), self.assertRaises(trial.Stop):
                trial.omp_version(output)


if __name__ == '__main__':
    unittest.main()
