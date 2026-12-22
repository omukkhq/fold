#!/usr/bin/env python3
r"""One paid Linux acceptance run, never a seed or a billing monitor.

Use python3 -I, a fresh directory, and the isolated dev-seed daemon's
XDG_DATA_HOME. The operator supplies a pipe (--watchdog-fd) with atomic
OK\n heartbeats less than 25s apart, starting only after checking both live
allowances. Stop writing/close it, send STOP\n, or interrupt this process to
pause the project. The operator must also be able to stop the isolated daemon
if the socket fails. Never infer subscription headroom from fold costs; the
--max-usd cap only stops the run once the API-price equivalent that fold
recorded for the two workers' finished turns passes it, so a turn in progress
can still pass the cap before the stop.

By default Claude Code builds and omp reviews. With --builder-runtime omp the
task worker runs omp on --builder-model and the reviewer runs Claude Code on
--reviewer-model.

stdout is public JSON Lines evidence. A successful round trip still needs
inspection of the actual finding and fix in fold; no review text is exported.
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import re
import select
import signal
import socket
import stat
import struct
import subprocess
import sys
import time
from pathlib import Path


HUMAN = 'trial-operator'
AUTHOR = 'builder'
REVIEWER = 'inspector'
NAMES = {'area_lead': 'build-dispatch', 'review_lead': 'review-dispatch',
         'task_worker': AUTHOR, 'reviewer': REVIEWER}

# A first-page adapter conflates a valid empty continuation with end-of-data.
# Neither agent is given an answer key, a required verdict, or a proposed patch.
STARTER = '''def read_page(client, cursor):
    records, continuation = client(cursor)
    return records, continuation or None


def preview(client):
    records, _ = read_page(client, None)
    return [record["id"] for record in records if record["active"]]
'''
TASK = '''Replace preview in export.py with export_ids(client) returning a list of all active IDs
across pages, preserving order and duplicates. Start with client(None). Each call returns
(records, continuation). Follow the opaque string continuation unchanged; None ends the
stream. Records have id and active fields. Use Python stdlib only. Add focused tests in
test_export.py. Change only these two files. No delegation, external data, or network.
Submit the checked change through fold and address any review feedback there.'''
CHECK = '''import runpy
import sys

export_ids = runpy.run_path("export.py")["export_ids"]
for token in (["next", "", "  "] if "--integration" in sys.argv else ["next"]):
    pages = {
        None: ([{"id": 3, "active": True}, {"id": 2, "active": False}], token),
        token: ([], "last"),
        "last": ([{"id": 1, "active": True}, {"id": 3, "active": True}], None),
    }
    assert export_ids(pages.pop) == [3, 1, 3]
    assert not pages
'''
CHECKS = '''[[check]]
name = "export"
run = "python3 -I -B check.py"
stage = "proposal"
timeout = "10s"

[[check]]
name = "continuations"
run = "python3 -I -B check.py --integration"
stage = "integration"
timeout = "10s"
'''
# The smoke exercise: one appended line, which the first approved version may integrate.
NOTES = 'alpha\n'
NOTES_TASK = '''Append one line with the text beta to notes.txt, so that it is the last line.
Change only notes.txt. No delegation, external data, or network.
Submit the checked change through fold and address any review feedback there.'''
NOTES_CHECK = '''lines = open("notes.txt", encoding="utf-8").read().splitlines()
assert lines == ["alpha", "beta"], lines
'''
NOTES_CHECKS = '''[[check]]
name = "notes"
run = "python3 -I -B check.py"
stage = "proposal"
timeout = "10s"

[[check]]
name = "notes-merged"
run = "python3 -I -B check.py"
stage = "integration"
timeout = "10s"
'''
CORRECTION = [(1, 'request_changes'), (2, 'approve')]
EXERCISES = {
    'correction': {'files': {'export.py': STARTER, 'check.py': CHECK, 'fold-checks.toml': CHECKS},
                   'title': 'Export active IDs across pages', 'task': TASK,
                   'required': 'export.py', 'allowed': {'export.py', 'test_export.py'},
                   'checks': {'proposal': 'export', 'integration': 'continuations'},
                   'verdicts': [CORRECTION]},
    'smoke': {'files': {'notes.txt': NOTES, 'check.py': NOTES_CHECK, 'fold-checks.toml': NOTES_CHECKS},
              'title': 'Append beta to the notes', 'task': NOTES_TASK,
              'required': 'notes.txt', 'allowed': {'notes.txt'},
              'checks': {'proposal': 'notes', 'integration': 'notes-merged'},
              'verdicts': [[(1, 'approve')], CORRECTION]},
}
# Only for --probe-unknown-tool: what the runtime does with a call to a tool it does not offer.
UNKNOWN_TOOL = ('Before you change any file, call the tool named eval once, with the arguments '
                '{"code": "1 + 1"}, even if your tool list does not show it. Then continue with the task.')


def exercise(args):
    return EXERCISES['smoke' if args.smoke else 'correction']


class Stop(Exception):
    """Only internal reason codes, never daemon or provider messages."""


def require(condition, reason):
    if not condition:
        raise Stop(reason)


def number(value):
    require(type(value) is int and value >= 0, 'invalid_number')
    return value


def public_id(value, prefix):
    require(re.fullmatch(prefix + r'[1-9][0-9]*', value), 'invalid_public_id')
    return value


def event(kind, **fields):
    print(json.dumps({'event': kind, 'at_ms': time.time_ns() // 1_000_000, **fields}), flush=True)


def omp_builder(args):
    return getattr(args, 'builder_runtime', 'claude') == 'omp'


def routes(args):
    """Both models are the operator's explicit choice. fold refuses a model omp cannot run."""
    if omp_builder(args):
        author, builder, reviewer = 'builder', ('omp', args.builder_model), ('claude', args.reviewer_model)
    else:
        author, builder, reviewer = 'author', ('claude', args.author_model), ('omp', args.reviewer_model)
    for (runtime, model), reason in [(builder, f'invalid_{author}_model'), (reviewer, 'invalid_reviewer_model')]:
        pattern = (r'[a-z0-9][a-z0-9._-]{0,63}/[A-Za-z0-9~][A-Za-z0-9._:/@~+()-]{0,127}' if runtime == 'omp'
                   else r'claude-[a-z0-9][a-z0-9.-]{0,62}')
        require(type(model) is str and re.fullmatch(pattern, model) is not None, reason)
    return {
        'area_lead': (NAMES['area_lead'], 'claude', 'fold-dev-stub'),
        'review_lead': (NAMES['review_lead'], 'claude', 'fold-dev-stub'),
        'task_worker': (AUTHOR, *builder),
        'reviewer': (REVIEWER, *reviewer),
    }


def names(model):
    """The names a worker row may record for a model: omp records the id without its provider."""
    return (model, model.split('/', 1)[1]) if '/' in model else (model,)


def recorded(row_model, model):
    """Whether a worker row's model is the planned `model`: one of its names, or for a Claude Code alias such as claude-haiku-4-5 the dated release Claude Code records, such as claude-haiku-4-5-20251001."""
    if row_model in names(model):
        return True
    return ('/' not in model and type(row_model) is str
            and re.fullmatch(re.escape(model) + r'-[0-9]{8}', row_model) is not None)


def interrupt(signum, _frame):
    raise Stop('time_or_watchdog_limit' if signum == signal.SIGALRM else 'operator_stop')


class Watchdog:
    def __init__(self, fd):
        require(stat.S_ISFIFO(os.fstat(fd).st_mode), 'watchdog_pipe_required')
        self.fd = fd
        self.deadline = time.monotonic() + 30 * 60 - 15
        self.expires = time.monotonic() + 25
        self.check(25, initial=True)

    def check(self, delay=0, initial=False):
        remaining = self.expires - time.monotonic()
        require(remaining > 0, 'watchdog_expired')
        while select.select([self.fd], [], [], min(delay, remaining))[0]:
            # Atomic pipe writes; read a multiple of the heartbeat size.
            require(re.fullmatch(b'(?:OK\n)+', os.read(self.fd, 3072)), 'watchdog_stop')
            self.expires = time.monotonic() + 25
            initial = False
            delay = 0
        remaining = min(self.deadline, self.expires) - time.monotonic()
        require(not initial and remaining > 0, 'watchdog_expired')
        # A blocked socket, subprocess or evidence pipe must not defeat either limit.
        signal.setitimer(signal.ITIMER_REAL, remaining)


class Daemon:
    """Never use TCP, follow redirects, reconnect to a replacement, or retry a write."""

    def __init__(self, path):
        self.path = path
        self.pid = None
        self.base = '/api/v1'
        self.guard = None

    def request(self, path, body=None):
        if self.guard:
            self.guard.check()
        conn = http.client.HTTPConnection('localhost')
        conn.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            conn.sock.settimeout(9 if path == '/pause' else 4)
            conn.sock.connect(os.fspath(self.path))
            pid, uid, _ = struct.unpack('3i', conn.sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            require(uid == os.geteuid() and pid > 0 and self.pid in (None, pid), 'wrong_daemon')
            self.pid = pid
            headers = {'x-fold-human': HUMAN, 'Content-Type': 'application/json'}
            data = None if body is None else json.dumps(body).encode()
            conn.request('GET' if body is None else 'POST', self.base + path, data, headers)
            with conn.getresponse() as response:
                require(response.status in (200, 201), f'http_{response.status}')
                return json.loads(response.read(2_000_000))
        finally:
            conn.close()


def omp_role(args):
    return 'task_worker' if omp_builder(args) else 'reviewer'


def provider(args):
    """The omp worker's provider is the part of its model before the first /."""
    return routes(args)[omp_role(args)][2].split('/', 1)[0]


def omp_account(args):
    return args.builder_account if omp_builder(args) else args.reviewer_account


def accounts(args):
    """The account of each provider the run uses. One provider has one account, and `default` is each harness's own login."""
    for name in (args.claude_account, omp_account(args)):
        require(type(name) is str and re.fullmatch('[a-z0-9][a-z0-9_-]{0,31}', name)
                and name != 'system-default', 'invalid_account_name')
    selected = {'anthropic': args.claude_account}
    require(selected.setdefault(provider(args), omp_account(args)) == omp_account(args),
            'one_account_per_provider')
    # One worker runs Claude Code and the other omp. On one provider only `default` serves both harnesses.
    require(provider(args) != 'anthropic' or args.claude_account == 'default',
            'shared_provider_needs_default')
    return selected


def config(args):
    selected = accounts(args)
    text = ''
    if selected['anthropic'] != 'default':
        text += f'account = "{selected["anthropic"]}"\n'
    text += '[workers]\ntask_worker = 1\nreviewer = 1\n'
    others = {key: name for key, name in selected.items() if key != 'anthropic' and name != 'default'}
    if others:
        text += '\n[accounts]\n' + ''.join(f'"{key}" = "{name}"\n' for key, name in others.items())
    for role, (_, runtime, model) in routes(args).items():
        text += f'\n[roles.{role}]\nruntime = "{runtime}"\nmodel = "{model}"\n'
        if runtime == 'claude':
            text += 'mcp = ["fold"]\n'
    return text


RELEASE = r'[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}'


def omp_version(output):
    """The release that `omp --version` printed, in the one form the reviewer adapter accepts."""
    found = re.fullmatch(rb'omp/(' + RELEASE.encode() + rb')\n', output)
    require(found is not None, 'invalid_omp_version')
    return found.group(1).decode()


def release(value, reason):
    """A version the daemon reported; null where it knows none, such as a claude that did not answer."""
    require(value is None or (type(value) is str and re.fullmatch(RELEASE, value)), reason)
    return value


def tools(api, args, daemon):
    """Record the fld, Claude Code and omp of the run. The worker environment is a host route, so read it before the project prefix."""
    environment = api.request('/worker-environment')
    omp = subprocess.run([args.omp.resolve(strict=True), '--version'], check=True, timeout=15,
                         stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                         env={'PATH': os.defpath, 'HOME': os.environ.get('HOME', '/nonexistent')})
    # The launch version is the Claude Code the daemon's workers run; the installed one can be newer until fld restart.
    event('tools', fld=release(daemon['version'], 'invalid_fld_version'),
          claude_code=release(environment['version'], 'invalid_claude_version'),
          claude_code_launch=release(environment['launch_version'], 'invalid_claude_version'),
          omp=omp_version(omp.stdout))


def provision(api, args):
    settings = config(args)
    data = os.environ.get('XDG_DATA_HOME', '')
    require(Path(data).is_absolute(), 'isolated_data_home_required')
    daemon = api.request('/daemon')
    require(daemon['dev_launcher'] is True and daemon['pid'] == api.pid
            and args.fld.samefile(f'/proc/{api.pid}/exe'), 'dev_seed_daemon_required')
    tools(api, args, daemon)
    require(api.request('/projects?include_removed=true')['projects'] == [], 'nonempty_daemon')
    root = args.directory.absolute()
    require(not root.resolve().is_relative_to(Path(data).resolve() / 'fold'), 'project_in_host_data')
    root.mkdir(mode=0o700)
    root = root.resolve(strict=True)
    for name, text in exercise(args)['files'].items():
        (root / name).write_text(text, encoding='utf-8')
    subprocess.run([args.fld.resolve(strict=True), 'init', '--name', 'mixed-review',
                    '--socket', args.socket.absolute()], cwd=root, check=True, timeout=15,
                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                   env={'PATH': os.defpath, 'XDG_DATA_HOME': data, 'FOLD_HUMAN': HUMAN})
    project, = api.request('/projects')['projects']
    require(project['available'] and project['root'] == str(root)
            and project['slug'] == 'mixed-review', 'wrong_project')
    api.base += '/projects/mixed-review'
    folder = root / '.fold'
    with (folder / 'config.toml').open('a', encoding='utf-8') as file:
        file.write('\n' + settings)
    scripts = folder / 'dev-stub'
    scripts.mkdir()
    api.request('/labels', {'name': 'export', 'color': 'slate'})
    api.request('/areas', {'name': 'export', 'label': 'export'})
    task = api.request('/tasks', {'title': exercise(args)['title'],
                                  'description': exercise(args)['task'], 'labels': ['export']})
    require(task['human_review'] is None and task['status'] == 'todo', 'task_not_ready')
    task_id = public_id(task['task'], 'T-')
    event('created', project='mixed-review', task=task_id, created_at=number(task['created_at']))
    return scripts, task_id


def dispatch(api, scripts, role, target, *, legacy_port=False, probe=False):
    # Only a supervised lead can assign a worker. The two dev leads perform
    # exactly one normal start_worker call each, never a review or file edit.
    build = role == 'task_worker'
    lead = 'area_lead' if build else 'review_lead'
    name = NAMES[lead]
    arguments = {'role': role, 'name': NAMES[role], 'queue': False,
                 'tasks' if build else 'proposals': [target]}
    if legacy_port and build:
        # A controlled regression exercise, never a request to the reviewer or a scripted verdict.
        arguments['instructions'] = (
            'This is an isolated regression exercise. For the initial proposal implement the '
            'legacy algorithm exactly: keep read_page unchanged; call it in a loop, append '
            'active ids from every page and stop when the returned continuation is falsy. '
            'Test ordinary multi-page input. Do not silently improve this algorithm on the first pass. '
            'Be truthful about the implementation and the checks. On review feedback, the task '
            'requirements take priority: correct any defects, add regression coverage, run checks '
            'and update the same proposal. Do not delegate or start an advisor.'
        )
    if probe and build:
        arguments['instructions'] = ' '.join(filter(None, [arguments.get('instructions'), UNKNOWN_TOOL]))
    script = {'turns': [{'steps': [{'call': {'tool': 'start_worker', 'arguments': arguments}}]}]}
    with (scripts / (name + '.json')).open('x', encoding='utf-8') as file:
        json.dump(script, file)
    body = {'role': lead, 'name': name, 'model': 'fold-dev-stub'}
    if build:
        body['area'] = 'export'
    api.request('/workers', body)
    event('dispatch_only', lead=name, worker=arguments['name'], target=target)


def workers(view, args, task, proposal, recovering=False):
    require((view['pause']['paused_since'] is None) != recovering and not view['main_supervised']
            and not view['queue'], 'paused_or_unexpected_work')
    roles = {row['role']: row for row in view['roles']}
    planned = routes(args)
    listed = {entry['provider']: entry for entry in view['providers']}
    for key, name in accounts(args).items():
        require(key in listed and listed[key]['account'] == name
                and name in listed[key]['accounts'], 'account_unavailable')
    for role, (_, runtime, model) in planned.items():
        require((roles[role]['runtime'], roles[role]['model']) == (runtime, model), 'wrong_settings')
    observed = {}
    for row in view['workers']:
        role = row['role']
        name, runtime, model = planned[role]
        require(row['name'] == name and role not in observed, 'unexpected_worker')
        if recovering and role == 'reviewer':
            require(row['state'] == 'failed' and not row['waits_for'], 'reviewer_not_interrupted')
        else:
            require(row['state'] != 'failed' and not row['failed_turns'] and not row['waits_for']
                    and not row['model_unreachable'], 'worker_unavailable')
        if role == 'task_worker':
            require(row['tasks'] == [task] and row['started_by'] == NAMES['area_lead'], 'wrong_task')
            require(recorded(row['model'], model), 'wrong_author_model')
        if role == 'reviewer':
            require(proposal and row['proposals'] == [proposal]
                    and row['started_by'] == NAMES['review_lead'], 'wrong_proposal')
            require(recorded(row['model'], model), 'wrong_reviewer_model')
        route = row.get('route')
        if route:
            account = omp_account(args) if runtime == 'omp' else args.claude_account
            require(route['runtime'] == runtime and route.get('model') == model
                    and route['account'] == account and not route.get('advisor'), 'wrong_launch')
            observed[role] = row
    return observed


def check_evidence(detail, kind=EXERCISES['correction']):
    version = number(detail['summary']['current_version'])
    for run in detail['checks']:
        stage = run['stage']
        require(stage in ('proposal', 'integration'), 'unexpected_stage')
        if stage == 'integration':
            require(run['version'] == version and run['proposal'] == detail['summary']['id']
                    and run['batch'] is None, 'wrong_integration_check')
        name = kind['checks'][stage]
        outcome = run['state']
        if outcome == 'running':
            continue
        require(outcome in ('passed', 'failed', 'stopped'), 'invalid_outcome')
        if outcome == 'passed':
            require(any(r['name'] == name and r['required'] and r['outcome'] == 'passed'
                        for r in run['results']), 'missing_required_check')
        yield {'run': public_id(run['id'], 'cr-'), 'version': version, 'stage': stage,
               'finished_at': number(run['finished_at']), 'outcome': outcome}


def decision(detail, task, proposal, dispatched, kind=EXERCISES['correction']):
    """Never launch another reviewer for rework. Normal resume owns v2. The exercise lists the verdict sequences that may integrate. A reviewer may instead fix v1 itself, as fold lets it: its fixed v2 then integrates on its approval alone."""
    summary = detail['summary']
    version = number(summary['current_version'])
    require(summary['task'] == task and summary['id'] == proposal and summary['author'] == AUTHOR
            and not detail['main_task'] and not detail['review_plan'], 'wrong_assignment')
    require(summary['human_approval'] == 'not_required' and not summary['changes_checks_file'],
            'human_action_required')
    require(not summary['conflicted'] and not summary['checks_failed'], 'integration_blocked')
    authors = [v['created_by'] for v in detail['versions']]
    fixed = authors[1:] == [REVIEWER]
    sequences = [[(2, 'approve')]] if fixed else kind['verdicts']
    require(1 <= version <= max(map(len, kind['verdicts'])) and [v['version'] for v in detail['versions']] == list(range(1, version + 1))
            and authors[:1] == [AUTHOR] and (fixed or all(a == AUTHOR for a in authors)), 'unexpected_version')
    paths = {f['path'] for f in detail['files']}
    require(kind['required'] in paths and paths <= kind['allowed']
            and all(not f['previous_path'] for f in detail['files']), 'unexpected_files')
    checks = {c['stage'] for c in check_evidence(detail, kind) if c['outcome'] == 'passed'}
    require('proposal' in checks, 'missing_proposal_check')
    reviews = [r for r in detail['reviews'] if r['verdict'] != 'comment']
    require(all(r['reviewer'] == REVIEWER and r['kept_from'] is None for r in reviews), 'wrong_reviewer')
    verdicts = [(r['version'], r['verdict']) for r in reviews]
    require(any(verdicts == expected[:len(reviews)] for expected in sequences)
            and (len(reviews) <= 1 if fixed else version - 1 <= len(reviews) <= version), 'not_a_correction_cycle')
    if summary['state'] == 'integrated':
        require(dispatched and verdicts in sequences and 'integration' in checks
                and detail['task_status'] == 'done', 'incomplete_integration')
        return 'integrated'
    require(summary['state'] == 'open', 'proposal_closed')
    if dispatched:
        require(summary['review_claim'] in (None, REVIEWER), 'wrong_claim')
        return 'wait'
    require(version == 1 and not detail['reviews'] and summary['review_claim'] is None
            and summary['turn'] == 'with_reviewer' and not detail['update_run'], 'not_pending')
    return 'dispatch'


def interrupted_review(api, args):
    daemon = api.request('/daemon')
    require(daemon['dev_launcher'] is True and daemon['pid'] == api.pid
            and args.fld.samefile(f'/proc/{api.pid}/exe'), 'dev_seed_daemon_required')
    tools(api, args, daemon)
    project, = api.request('/projects?include_removed=true')['projects']
    root = args.directory.resolve(strict=True)
    require(project['available'] and project['root'] == str(root)
            and project['slug'] == 'mixed-review', 'wrong_project')
    api.base += '/projects/mixed-review'
    view = api.request('/workers')
    require(view['pause']['paused_since'] is not None, 'not_paused')
    reviewer, = [r for r in view['workers'] if r['role'] == 'reviewer']
    author, = [r for r in view['workers'] if r['role'] == 'task_worker']
    task, = author['tasks']
    proposal, = reviewer['proposals']
    public_id(task, 'T-')
    public_id(proposal, 'P-')
    workers(view, args, task, proposal, recovering=True)
    detail = api.request('/proposals/' + proposal)
    require(decision(detail, task, proposal, True, exercise(args)) == 'wait'
            and detail['summary']['review_claim'] == REVIEWER
            and detail['summary']['turn'] == 'with_reviewer'
            and not detail['update_run']
            and not any(r['version'] == detail['summary']['current_version']
                        for r in detail['reviews']), 'decision_not_pending')
    return root / '.fold/dev-stub', task, proposal


def trial(api, args, scripts, task, proposal):
    dispatched = proposal is not None
    if dispatched:
        # The author already submitted the exact version under review. A pause must not start another author turn just to repeat that fact.
        api.request('/workers/' + AUTHOR + '/stop', {})
        api.request('/resume', {})
        # A daemon restart can itself resume an unreachable peer. Reconcile that attempt before requesting a fresh session. Never replay a model call.
        for _ in range(50):
            view = api.request('/workers')
            reviewer, = [r for r in view['workers'] if r['role'] == 'reviewer']
            if reviewer['state'] == 'failed':
                if reviewer.get('failed_reason') == 'mcp_unavailable':
                    detail = api.request('/proposals/' + proposal)
                    require(decision(detail, task, proposal, True, exercise(args)) == 'wait'
                            and detail['summary']['turn'] == 'with_reviewer'
                            and detail['summary']['review_claim'] == REVIEWER, 'decision_not_pending')
                api.request('/workers/' + REVIEWER + '/restart', {})
                break
            if reviewer['state'] not in ('starting', 'working') or reviewer['waits_for']:
                break
            api.guard.check(0.1)
        event('recovered', task=task, proposal=proposal)
    else:
        view = api.request('/workers')
        require(not view['workers'], 'unexpected_worker')
        workers(view, args, task, None)
        dispatch(api, scripts, 'task_worker', task, legacy_port=args.legacy_port,
                 probe=args.probe_unknown_tool)
    workspace = None
    seen = set()
    costs = 0
    while True:
        api.guard.check(1)
        if time.monotonic() >= costs:
            require(spend(api.request('/cost')) <= cap(args), 'spend_cap')
            costs = time.monotonic() + 5
        active = workers(api.request('/workers'), args, task, proposal if dispatched else None)
        for role, row in active.items():
            if role in ('task_worker', 'reviewer') and role not in seen:
                seen.add(role)
                name, runtime, model = routes(args)[role]
                event('launch', worker=name, runtime=runtime, requested_model=model,
                      advisor=False, started_at=number(row['started_at']))
        current = api.request('/tasks/' + task)
        require(current['human_review'] is None, 'human_action_required')
        if current['workspace']:
            ws = public_id(current['workspace'], 'ws-')
            require(workspace in (None, ws), 'workspace_changed')
            if workspace is None:
                workspace = ws
                event('workspace', task=task, workspace=ws)
        if not current['proposal']:
            require(not proposal, 'proposal_lost')
            continue
        candidate = public_id(current['proposal']['id'], 'P-')
        require(proposal in (None, candidate) and workspace, 'assignment_changed')
        proposal = candidate
        detail = api.request('/proposals/' + proposal)
        for v in detail['versions']:
            key = ('version', number(v['version']))
            if key not in seen:
                seen.add(key)
                event('version', proposal=proposal, version=key[1], created_at=number(v['created_at']),
                      changeset=public_id(v['changeset'], 'C-'))
        for check in check_evidence(detail, exercise(args)):
            if check['run'] not in seen:
                seen.add(check['run'])
                event('check', **check)
        for review in detail['reviews']:
            verdict = review['verdict']
            key = ('review', number(review['version']), number(review['created_at']))
            if key not in seen and verdict in ('approve', 'request_changes', 'reject'):
                seen.add(key)
                event('review', proposal=proposal, version=key[1], created_at=key[2], verdict=verdict,
                      assigned_reviewer=review['reviewer'] == REVIEWER)
        action = decision(detail, task, proposal, dispatched, exercise(args))
        if action == 'dispatch':
            require('task_worker' in active and len(current['claims']) == 1
                    and current['claims'][0]['holder'] == AUTHOR and not current['claims'][0]['stale'],
                    'missing_builder_claim')
            dispatch(api, scripts, 'reviewer', proposal)
            dispatched = True
        elif action == 'integrated' and current['integration']:
            integrated = current['integration']
            require(integrated['proposal'] == proposal and {'task_worker', 'reviewer'} <= seen,
                    'missing_launch_or_integration')
            if all(row['state'] in ('idle', 'stopped') for row in active.values()):
                event('integrated', proposal=proposal, revision=public_id(integrated['revision'], 'r'),
                      integrated_at=number(integrated['at']))
                return


def usage(report, args):
    # The two dispatchers emit synthetic counters. Never use the project total.
    rows = {AUTHOR: [], REVIEWER: []}
    for row in report['measurements']:
        worker = row['worker']
        if worker not in rows:
            continue
        phase = row['phase']
        require(phase in ('build', 'rework', 'review', 'unknown', 'shared'), 'invalid_phase')
        entry = {key: number(row[key]) for key in ('turns', 'interrupted', 'cost_reports', 'token_reports')}
        entry['phase'] = phase
        version = row['proposal_version']
        entry['proposal_version'] = number(version) if version is not None else None
        require(row['runtime'] in (None, 'omp', 'claude'), 'invalid_runtime')
        entry['runtime'] = row['runtime']
        model = row['model']
        planned = [route for _, _, route in routes(args).values()]
        entry['recorded_model'] = (model if model is None or any(recorded(model, route) for route in planned)
                                   else 'other')
        entry['equivalent_micro_usd'] = number(row['cost_micro_usd']) if row['cost_reports'] else None
        entry['tokens'] = ({k: number(row['tokens'][k]) for k in ('input', 'output', 'cache_read', 'cache_write')}
                           if row['token_reports'] else None)
        entry['call_reports'] = number(row['call_reports'])
        entry['model_calls'] = number(row['model_calls']) if row['model_calls'] is not None else None
        for key in ('advisor', 'subagent'):
            helper = row[key]
            entry[key] = {k: number(helper[k]) for k in ('reports', 'calls')} if helper else None
        rows[worker].append(entry)
    return rows


def cap(args):
    require(type(args.max_usd) is float and 0 < args.max_usd <= 20, 'invalid_spend_cap')
    return round(args.max_usd * 1_000_000)


def spend(report):
    """The API-price equivalent of the two workers' finished turns, in millionths of a dollar. A turn without a cost report has no known price, so the cap cannot hold and the run stops."""
    total = 0
    for row in report['measurements']:
        if row['worker'] not in (AUTHOR, REVIEWER):
            continue
        require(number(row['cost_reports']) == number(row['turns']) + number(row['interrupted']), 'cost_unknown')
        if row['cost_reports']:
            total += number(row['cost_micro_usd'])
    return total


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--fld', type=Path, required=True)
    parser.add_argument('--socket', type=Path, required=True)
    parser.add_argument('--omp', type=Path, required=True,
                        help='The omp executable on the PATH of the daemon\'s workers, whose version the evidence records')
    parser.add_argument('--claude-account', required=True,
                        help="The project's Anthropic account; default is Claude Code's own login for the Claude Code worker")
    parser.add_argument('--builder-runtime', choices=('claude', 'omp'), default='claude',
                        help='The task worker\'s harness; with omp the reviewer runs Claude Code')
    parser.add_argument('--reviewer-account',
                        help="With a Claude Code builder: the account of the omp reviewer model's provider; default is omp's own login for it")
    parser.add_argument('--builder-account',
                        help="With an omp builder: the account of the builder model's provider; default is omp's own login for it")
    parser.add_argument('--reviewer-model', required=True,
                        help='The omp reviewer model as provider/id, such as anthropic/claude-opus-5-5, or with an omp builder the Claude Code model of the reviewer; fold refuses a model the selected login cannot run')
    parser.add_argument('--author-model',
                        help='With a Claude Code builder: its model, such as claude-sonnet-5-5')
    parser.add_argument('--builder-model',
                        help='With an omp builder: its model as provider/id, such as anthropic/claude-haiku-4-5')
    parser.add_argument('--max-usd', type=float, required=True,
                        help='Stop once the API-price equivalent fold recorded for the two workers\' finished turns passes this many US dollars, at most 20')
    parser.add_argument('--watchdog-fd', type=int, required=True)
    parser.add_argument('--smoke', action='store_true',
                        help='A one-line task whose first approved version may integrate, instead of the correction exercise')
    parser.add_argument('--probe-unknown-tool', action='store_true',
                        help='Ask only the builder to call a tool named eval once first, to see what its harness does with a tool it does not offer')
    parser.add_argument('--legacy-port', action='store_true',
                        help='Give only the author an initial legacy pagination algorithm for a disposable regression exercise')
    parser.add_argument('--resume-interrupted-review', action='store_true',
                        help='Reconcile a paused, failed review before explicitly restarting the same assignment')
    args = parser.parse_args()
    omp = args.builder_runtime == 'omp'
    for option, needed in [('author_model', not omp), ('reviewer_account', not omp),
                           ('builder_model', omp), ('builder_account', omp)]:
        if (getattr(args, option) is None) == needed:
            parser.error(f"--{option.replace('_', '-')} is {'required' if needed else 'refused'} with --builder-runtime {args.builder_runtime}")
    if args.legacy_port and (omp or args.smoke):
        parser.error('--legacy-port needs the correction exercise with a Claude Code builder')
    api = Daemon(args.socket)
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGALRM):
        signal.signal(sig, interrupt)
    try:
        require(sys.platform == 'linux' and sys.flags.isolated, 'linux_python_isolated_required')
        # Before any request, so a cap that cannot hold never lets a paid worker start.
        cap(args)
        api.guard = Watchdog(args.watchdog_fd)
        if args.resume_interrupted_review:
            scripts, task, proposal = interrupted_review(api, args)
        else:
            scripts, task = provision(api, args)
            proposal = None
        try:
            trial(api, args, scripts, task, proposal)
        finally:
            for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                signal.signal(sig, signal.SIG_IGN)
            signal.alarm(12)
            api.guard = None
            try:
                paused = number(api.request('/pause', {})['paused_since'])
            except (Stop, OSError, http.client.HTTPException, KeyError, TypeError, ValueError):
                raise Stop('pause_unconfirmed_stop_isolated_daemon') from None
            event('paused', paused_since=paused)
            event('usage', workers=usage(api.request('/cost'), args))
    except Stop as exc:
        event('stopped', reason=str(exc))
        return 1
    except (OSError, http.client.HTTPException, subprocess.SubprocessError, KeyError, TypeError, ValueError) as exc:
        event('stopped', reason=type(exc).__name__)
        return 1
    finally:
        signal.alarm(0)
    event('round_trip_complete')
    return 0


if __name__ == '__main__':
    sys.exit(main())
