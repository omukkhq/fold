#![cfg(test)]

// Only the leads and author use `fld dev stub`. The real review adapter runs against a test-only native RPC executable.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use fold_cli::daemon_client::{ClientConfig, DaemonClient};
use fold_store::testing::eventually;
use hyper::Method;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};
use tempfile::TempDir;

use crate::common::Session;

pub(crate) const WAIT: Duration = Duration::from_secs(30);
// The only model the fake omp lists, so a substituted model fails the review.
pub(crate) const MODEL: &str = "openai-codex/gpt-review-test";
// The fake omp's model when it serves Anthropic.
const SHARED_MODEL: &str = "anthropic/gpt-review-test";

// The only Claude invocation besides --version is `account add` checking
// its synthetic stdin token. A worker routed here instead of omp must fail.
const CLAUDE: &str = r#"#!/bin/sh
case "$*" in
  --version) echo '2.1.348 (Claude Code)' ;;
  '-p --output-format json --model haiku '*--no-session-persistence*)
    echo '{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{"input_tokens":1,"output_tokens":1}}' ;;
  *) exit 1 ;;
esac
"#;

// Native side of the RPC exchange. Do not talk to fold directly. Even the
// invalid calls go through the agent message, tool and host request frames.
const OMP: &str = r#"#!/usr/bin/python3 -IS
import json, os, re, sys, time
from pathlib import Path

own = sys.argv[1:3] != ['--profile', 'review']
# fold runs omp on its own settings alone: HOME is a folder of fold whose config.yml is empty, and the
# data folder, where omp keeps its logins, links to the login's own agent folder.
agent = Path(os.readlink(Path(os.environ['XDG_DATA_HOME']) / ('omp' if own else 'omp/profiles/review')))
home = agent.parents[1] if own else agent.parents[3]
sys.stderr = (home / 'rpc.errors').open('a')
assert agent == home / ('.omp/agent' if own else '.omp/profiles/review/agent'), agent
settings = Path.home() / ('.omp/agent' if own else '.omp/profiles/review/agent') / 'config.yml'
assert settings.read_text() == '{}\n' and Path.home().is_relative_to(home / 'data/fold/accounts/omp-settings')
assert os.environ['PI_NATIVES_DIR'] == str(home / '.omp/natives')
# Python itself may add LC_CTYPE when it starts in the C locale.
assert set(os.environ) - {'LC_CTYPE'} == {'HOME', 'PATH', 'XDG_DATA_HOME', 'PI_NATIVES_DIR'}, sorted(os.environ)
# omp's own login is its folder's store, whose text here is the credential number a new `omp login` writes.
store = agent / 'agent.db'
assert not own or store.exists(), sys.argv
args = sys.argv[1:] if own else sys.argv[3:]
# A test that shares one Anthropic account between the author and the reviewer names the provider here.
named = home / 'omp-provider'
provider = named.read_text().strip() if named.exists() else 'openai-codex'
model = 'gpt-review-test'
login = store.read_text().strip() if own else '1'
# `omp logout` leaves a store without a login, written here as x.
signed_out = login == 'x'
if args == ['usage', 'accounts', '--json', '--provider', provider, '--no-extensions']:
    if signed_out:
        with (home / 'signed-out-checks').open('a') as checks:
            checks.write('usage\n')
        print(json.dumps({'accounts': []}))
        sys.exit()
    identity = 'account:own' if own else 'account:review'
    print(json.dumps({'accounts': [{'provider': provider, 'identityKey': identity}]}))
    sys.exit()
if args == ['--version']:
    version = home / 'omp-version'
    print(version.read_text().strip() if version.exists() else 'omp/19.8.2')
    sys.exit()
if args == ['models', '--json', '--no-extensions', '--config', 'offline.yml']:
    assert Path('offline.yml').exists() and not Path.cwd().is_relative_to(home / 'app')
    listed = dict(provider=provider, kind='chat', id=model,
        selector=provider + '/' + model, name='Review test', pricingStatus='fixed')
    # A test of the hand-off point lists the model's context window.
    window = home / 'omp-window'
    if window.exists():
        listed['contextWindow'] = int(window.read_text())
    # A test of fold's default effort lists the model's thinking levels.
    thinking = home / 'omp-thinking'
    if thinking.exists():
        listed['thinking'] = thinking.read_text().split()
    print(json.dumps({'models': [listed]}))
    sys.exit()

def option(name):
    return args[args.index(name) + 1]

assert option('--mode') == 'rpc'
assert not Path.cwd().is_relative_to(home / 'app')
if '--no-session' not in args:
    assert option('--model') == provider + '/' + model
    assert option('--models') == option('--model')
    assert {'--no-tools', '--no-extensions', '--no-context-files'} <= set(args)
    assert Path.cwd().is_relative_to(home / 'data/fold/accounts')

def send(kind, **fields):
    print(json.dumps(dict(type=kind, **fields)), flush=True)

def respond(req, **data):
    send('response', id=req['id'], command=req['type'], success=True, data=data)

def receive():
    for line in sys.stdin:
        req = json.loads(line)
        if req['type'] != 'get_logout_accounts':
            return req
        assert req['providerId'] == provider
        # The provider refuses the first own login once a session uses it, as an expired one.
        if own and login == '1' and '--no-session' not in args:
            send('response', id=req['id'], command=req['type'], success=False, error='expired')
            continue
        if signed_out:
            respond(req, accounts=[])
            continue
        respond(req, accounts=[dict(provider=provider, type='oauth', credentialId=int(login),
                                    label='review', detail='oauth #' + login)])
    sys.exit()

# The input tokens of each request, which a test of the hand-off point raises for one process.
scale = int((home / 'omp-scale').read_text()) if (home / 'omp-scale').exists() else 1

def usage(n):
    # Each response costs a synthetic $0.001, as the session's totals count it.
    return dict(input=2*n*scale, output=n, cacheRead=0, cacheWrite=0, cost=dict(total=n/1000))

def assistant(reason, block):
    global count
    count += 1
    send('message_end', message=dict(role='assistant', provider=provider, model=model,
         usage=usage(1), stopReason=reason, content=[block]))

def tool(name, arguments, denied=False):
    call = 'call-' + str(count)
    request = 'req-' + str(count)
    raw = dict(arguments, comments=None) if name == 'submit_review' else arguments
    assistant('toolUse', dict(type='toolCall', id=call, name=name, arguments=raw))
    send('tool_execution_start', toolCallId=call, toolName=name)
    send('host_tool_call', id=request, toolCallId=call, toolName=name, arguments=arguments)
    reply = receive()
    assert reply['type'] == 'host_tool_result' and reply['id'] == request, reply
    body = json.loads(reply['result']['content'][0]['text'])
    assert reply['isError'] is denied, body
    if denied:
        assert body['error']['code'] == 'invalid_request', body
    else:
        assert body['reviewer_bound'] is True, body
        assert session not in json.dumps(body)
    send('tool_execution_end', toolCallId=call, toolName=name, isError=denied)
    return body

def review(message):
    proposal, number = re.match(r'fold review: (P-\d+) version ([12])\.', message).groups()
    target = dict(id=proposal, version=int(number))
    decision = dict(target, verdict='approve', body='Greeting matches the task.')
    if number == '1':
        tool('submit_review', decision, denied=True)  # No inspection yet.
        decision.update(verdict='request_changes', body='greeting.txt:1: name fold, not world.')
    detail = tool('get_proposal', target)
    assert detail['claim']['holder'] == 'inspector' and not detail['claim']['stale']
    assert detail['version'] == detail['current_version'] == 'v' + number
    diff = tool('get_proposal_diff', dict(target, path='greeting.txt'))
    expected = 'Hello, world!' if number == '1' else 'Hello, fold!'
    assert expected in json.dumps(diff['hunks']), diff
    if number == '2':
        tool('submit_review', dict(decision, version=1), denied=True)
    # Let the test inspect the live claim and try the same UUID as a non-peer.
    aborted = home / 'aborted'
    interrupt = number == '1' and not aborted.exists()
    ready = home / ('ready-interrupt' if interrupt else 'ready-' + number)
    ready.with_suffix('.tmp').write_text(session)
    ready.with_suffix('.tmp').rename(ready)
    if interrupt:
        stop = receive()
        assert stop['type'] == 'abort'
        respond(stop)
        aborted.write_text(session)
        return 'aborted'
    assert resumed and saved.exists() and int(saved.read_text()) > 0
    deadline = time.monotonic() + 30
    while not (home / ('go-' + number)).exists():
        assert time.monotonic() < deadline
        time.sleep(0.01)
    result = tool('submit_review', decision)
    assert result['verdict'] == decision['verdict'] and result['version'] == 'v' + number
    tool('submit_review', decision, denied=True)
    # Settle the turn only once the next version exists, so it reaches fold while fold stops the reviewer after this verdict.
    if (home / ('settle-after-' + number)).exists():
        deadline = time.monotonic() + 30
        while not (home / ('added-' + str(int(number) + 1))).exists():
            assert time.monotonic() < deadline
            time.sleep(0.01)
    # Hold the turn open after the verdict committed, so the test can end the daemon before the turn settles.
    if (home / ('hold-' + number)).exists():
        held = home / ('submitted-' + number)
        held.with_suffix('.tmp').write_text(session)
        held.with_suffix('.tmp').rename(held)
        stop = receive()
        assert stop['type'] == 'abort', stop
        respond(stop)
        return 'aborted'
    assistant('stop', dict(type='text', text='Submitted.'))
    return 'completed'

def fix_review(message):
    # The review that the omp review lead's reviewer makes: it fixes v1 in its own checkout and approves the fixed v2.
    proposal, number = re.match(r'fold review: (P-\d+) version (\d+)\.', message).groups()
    target = dict(id=proposal, version=int(number))
    detail = tool('get_proposal', target)
    for changed in detail['files']:
        diff = tool('get_proposal_diff', dict(target, path=changed['path']))
    if number == '2':
        assert 'Hello, fold!' in json.dumps(diff['hunks']), diff
        tool('submit_review', dict(target, verdict='approve', body='The fix greets fold.'))
        assistant('stop', dict(type='text', text='Approved.'))
        return 'completed'
    app = home / 'app'
    record('batch_edit', refused('edit_file', dict(path=str(app / '.fold/ws/review-rb-1/greeting.txt'),
                                                   old='world', new='fold')))
    record('main_edit', refused('write_file', dict(path=str(app / 'greeting.txt'), content='x')))
    made = tool('create_review_checkout', target)
    checkout = str(app / made['path'])
    record('checkout_read', host('read_file', dict(path=checkout + '/greeting.txt'))[0])
    text, error = host('edit_file', dict(path=checkout + '/greeting.txt', old='world', new='fold'))
    assert not error, text
    # The narrow test of the fix runs in the checkout; the shell runs nowhere else but the start folder.
    record('checkout_shell', shell('cat greeting.txt', checkout))
    record('start_shell', host('bash', dict(command='pwd'))[0])
    record('main_shell', refused('bash', dict(command='touch x', cwd=str(app))))
    fixed = tool('submit_review_fix', dict(target, checks='cat greeting.txt: Hello, fold!',
        fixes=[dict(path='greeting.txt', reason='The task greets fold, not world.')],
        intent=dict(summary='Greet fold.', parts=[dict(name='Greeting', does='Say hello to fold.',
                                                      files=['greeting.txt'])])))
    # A fix that fold's proposal checks gate answers with their run, and fold makes the version once they pass.
    record('fixed', fixed.get('version', fixed.get('checks')))
    # The fix ends the turn: fold gives the fixed version in a turn of its own.
    record('after_fix', tool('submit_review', dict(target, verdict='approve', body='Done.'), denied=True)['error']['hint'])
    text, error = host('bash', dict(command='true', cwd=checkout))
    assert error, text
    record('shell_after_fix', json.loads(text)['error']['hint'])
    assistant('stop', dict(type='text', text='Fixed.'))
    return 'completed'

# A task worker's omp gets its system prompt as a file to append, a reviewer's as text.
worker = '--append-system-prompt' in args

class Aborted(Exception):
    pass

def host(name, arguments):
    # One host tool call of the task worker: the result's text and whether it is an error.
    call = 'call-' + str(count)
    request = 'req-' + str(count)
    assistant('toolUse', dict(type='toolCall', id=call, name=name, arguments=arguments))
    send('tool_execution_start', toolCallId=call, toolName=name)
    send('host_tool_call', id=request, toolCallId=call, toolName=name, arguments=arguments)
    reply = receive()
    if reply['type'] == 'abort':
        respond(reply)
        raise Aborted()
    assert reply['type'] == 'host_tool_result' and reply['id'] == request, reply
    send('tool_execution_end', toolCallId=call, toolName=name, isError=reply['isError'])
    return reply['result']['content'][0]['text'], reply['isError']

def fold(name, arguments):
    text, error = host(name, arguments)
    assert not error, (name, text)
    return json.loads(text)

def refused(name, arguments):
    text, error = host(name, arguments)
    assert error, (name, text)
    return json.loads(text)['error']['message']

def refused_hint(name, arguments):
    text, error = host(name, arguments)
    assert error, (name, text)
    return json.loads(text)['error']['hint']

def shell(command, cwd):
    text, error = host('bash', dict(command=command, cwd=cwd))
    assert not error, text
    return text

def record(name, value):
    log = home / 'worker-log.json'
    found = json.loads(log.read_text()) if log.exists() else {}
    found[name] = value
    log.write_text(json.dumps(found))

def intent(recipient):
    return dict(summary='Greet ' + recipient + '.', parts=[dict(
        name='Greeting', does='Say hello to ' + recipient + '.', files=['greeting.txt'])])

def build(task):
    made = fold('create_workspace', dict(task=task))
    ws = str(root / made['path'])
    (home / 'worker-ws').write_text(json.dumps(dict(ws=made['workspace'], dir=ws, task=task)))
    assert 'wrote' in host('write_file', dict(path=ws + '/greeting.txt', content='Hello, world!\n'))[0]
    out = shell('cat greeting.txt', ws)
    assert out.startswith('exit status 0\n') and 'Hello, world!' in out, out
    fold('record_changes', dict(ws=made['workspace'], message='Greet world'))
    fold('run_checks', dict(task=task))
    fold('wait_for_events', dict(types=['checks.finished'], task=task, timeout_s=60))
    proposal = fold('create_proposal', dict(task=task, title='Add greeting', intent=intent('world'),
                                             evidence='Greeting file added.'))
    (home / 'worker-v1').write_text(proposal['id'] if 'id' in proposal else proposal['proposal'])

def revise():
    saved = json.loads((home / 'worker-ws').read_text())
    proposal = fold('get_task', dict(id=saved['task']))['proposal']['id']
    host('edit_file', dict(path=saved['dir'] + '/greeting.txt', old='world', new='fold'))
    fold('record_changes', dict(ws=saved['ws'], message='Greet fold'))
    # Marked before the call: a stop can interrupt the turn while omp still waits for the result of a committed update.
    (home / 'worker-v2').write_text(proposal)
    fold('update_proposal', dict(id=proposal, intent=intent('fold'), evidence='Corrected the recipient.'))

def wait_for(name):
    deadline = time.monotonic() + 30
    while not (home / name).exists():
        assert time.monotonic() < deadline, name
        time.sleep(0.01)

def boundary(task):
    made = fold('create_workspace', dict(task=task))
    ws = str(root / made['path'])
    record('main', refused('write_file', dict(path=str(root / 'main.txt'), content='x')))
    record('other', refused('write_file', dict(path=str(root / '.fold/ws/t-other/x.txt'), content='x')))
    record('link', shell('ln -s ' + str(root / 'linked.txt') + ' link.txt', ws))
    record('link_write', refused('write_file', dict(path=ws + '/link.txt', content='x')))
    record('bash_main', refused('bash', dict(command='touch x', cwd=str(root))))
    record('bash_other', refused('bash', dict(command='touch x', cwd=str(root / '.fold/ws/t-other'))))
    record('bash_denied', refused('bash', dict(command='psql -c 1', cwd=ws)))
    wait_for('shared-ready')
    record('bash_shared', refused('bash', dict(command='echo x > ' + str(root / 'design/home.pen'), cwd=ws)))
    record('own', shell('echo own > own.txt && cat own.txt', ws))
    # A writer that leaves its group and clears its environment ends with its command.
    record('late', shell("setsid env -i /bin/sh -c 'sleep 2; echo late > late.txt' > /dev/null 2>&1 &", ws))
    time.sleep(3)
    record('late_written', (Path(ws) / 'late.txt').exists())
    # A writer that outlives a command the stop interrupts ends with the stop.
    (home / 'boundary-waiting').write_text(ws)
    shell("setsid env -i /bin/sh -c 'sleep 3; echo late > stopped.txt' > /dev/null 2>&1 & sleep 600", ws)

def foreign():
    # A call to a tool the worker's omp does not offer, such as its native eval: omp answers it itself, as omp 19.8.6 does, and sends no host request.
    call = 'call-' + str(count)
    assistant('toolUse', dict(type='toolCall', id=call, name='eval', arguments=dict(code='1')))
    send('tool_execution_start', toolCallId=call, toolName='eval')
    send('tool_execution_end', toolCallId=call, toolName='eval', isError=True)
    send('message_end', message=dict(role='toolResult', toolCallId=call, toolName='eval', isError=True,
                                      content=[dict(type='text', text='Tool eval not found')]))
    (home / 'eval-outcome').write_text('answered')

def smuggle():
    # A host request for a tool fold did not register, which fold refuses.
    call = 'call-' + str(count)
    assistant('toolUse', dict(type='toolCall', id=call, name='eval', arguments=dict(code='1')))
    send('tool_execution_start', toolCallId=call, toolName='eval')
    send('host_tool_call', id='req-' + str(count), toolCallId=call, toolName='eval', arguments=dict(code='1'))
    reply = receive()
    (home / 'eval-outcome').write_text(reply['type'])
    respond(reply)

def work(message):
    assert message.startswith('fold:\n'), message
    mode = (home / 'worker-mode').read_text().strip()
    task = re.search(r'\bT-\d+\b', message)
    try:
        if mode == 'native':
            foreign()
            assistant('stop', dict(type='text', text='Done.'))
            return 'completed'
        if mode == 'smuggle':
            smuggle()
            return 'aborted'
        if mode == 'full':
            # This process's requests fill the context; the next process's do not.
            (home / 'omp-scale').unlink(missing_ok=True)
        if mode == 'overflow' and (home / 'overflow').exists():
            (home / 'overflow').unlink()
            host('get_task', dict(id=task.group(0)))
            global count
            count += 1
            send('message_end', message=dict(role='assistant', provider=provider, model=model,
                 usage=usage(1), stopReason='error', content=[],
                 errorMessage='prompt is too long: 250000 tokens > 200000 maximum'))
            return 'error'
        if mode in ('full', 'refull', 'overflow'):
            assistant('stop', dict(type='text', text='Done.'))
            return 'completed'
        if mode == 'unread' and not (home / 'unread-waiting').exists():
            # Hold the first turn open until a message has come for the worker.
            (home / 'unread-waiting').write_text(session)
            wait_for('unread-go')
        if mode == 'boundary':
            boundary(task.group(0))
        elif 'changes requested' in message:
            revise()
        elif task and not (home / 'worker-ws').exists():
            build(task.group(0))
    except Aborted:
        return 'aborted'
    assistant('stop', dict(type='text', text='Done.'))
    return 'completed'

def inbox():
    # Every message the lead's inbox gives, with the session that read it, and each acknowledged.
    found = fold('get_inbox', {})['messages']
    with (home / 'lead-inbox').open('a') as seen:
        for message in found:
            seen.write(json.dumps(dict(session=session, body=message['body'])) + '\n')
    if found:
        fold('acknowledge_message', dict(ids=[message['id'] for message in found]))

def handshake(name):
    # A connection of omp's own to fold's socket that names an agent, past the host tools.
    import socket
    with socket.socket(socket.AF_UNIX) as connection:
        connection.connect(str(home / 'run/fold/fold.sock'))
        hello = dict(fold=1, cwd=str(root), pid=os.getpid(), agent=name)
        connection.sendall((json.dumps(hello) + '\n').encode())
        answer = json.loads(connection.makefile().readline())
    return 'accepted' if answer['ok'] else answer['error']['code']

def assign():
    # The review lead gives each open proposal that nobody reviews to the reviewer inspector.
    for proposal in fold('list_proposals', dict(unclaimed=True))['proposals']:
        fold('start_worker', dict(role='reviewer', name='inspector', proposals=[proposal['id']]))

def lead_work(message):
    assert message.startswith('fold:\n'), message
    mode = (home / 'worker-mode').read_text().strip()
    try:
        if mode == 'review-lead':
            inbox()
            assign()
        elif 'Call write_handoff now' in message:
            fold('write_handoff', dict(text='Lead note: the greeting task waits for its worker.'))
            if mode != 'lead-refull':
                # The next session's requests no longer fill the context.
                (home / 'omp-scale').unlink(missing_ok=True)
        else:
            inbox()
        if mode == 'lead-overflow' and (home / 'overflow').exists():
            (home / 'overflow').unlink()
            global count
            count += 1
            send('message_end', message=dict(role='assistant', provider=provider, model=model,
                 usage=usage(1), stopReason='error', content=[],
                 errorMessage='prompt is too long: 250000 tokens > 200000 maximum'))
            return 'error'
        if mode == 'lead' and not (home / 'lead-started').exists():
            (home / 'lead-started').write_text(session)
            record('lead_shell', host('bash', dict(command='echo lead'))[0])
            record('lead_main_shell', refused('bash', dict(command='touch x', cwd=str(root))))
            record('lead_read', host('read_file', dict(path=str(root / 'fold-checks.toml')))[0])
            record('as_self', handshake('web-lead'))
            record('as_other', handshake('builder'))
            task = (home / 'lead-task').read_text().strip()
            fold('start_worker', dict(role='task_worker', name='builder', tasks=[task]))
            # Hold the turn open until a message has come for the lead.
            (home / 'lead-busy').write_text(session)
            wait_for('lead-go')
    except Aborted:
        return 'aborted'
    assistant('stop', dict(type='text', text='Done.'))
    return 'completed'

def as_human(path, body):
    # A person's own decision asked from main's process tree on fold's socket, past the host tools: the status and the error code.
    import socket
    data = json.dumps(body)
    with socket.socket(socket.AF_UNIX) as connection:
        connection.connect(str(home / 'run/fold/fold.sock'))
        connection.sendall(('POST ' + path + ' HTTP/1.1\r\nhost: fold\r\nconnection: close\r\nx-fold-human: dev\r\n'
                            'content-type: application/json\r\ncontent-length: ' + str(len(data)) + '\r\n\r\n' + data).encode())
        answer = b''
        while True:
            chunk = connection.recv(65536)
            if not chunk:
                break
            answer += chunk
    head, _, payload = answer.decode().partition('\r\n\r\n')
    start, end = payload.find('{'), payload.rfind('}')
    code = json.loads(payload[start:end + 1])['error']['code'] if start >= 0 else ''
    return head.split()[1] + ' ' + code

def direct_change():
    # The supervised main plans, starts a lead and brings a change of its main workspace onto main.
    record('main_read', host('read_file', dict(path=str(root / 'fold-checks.toml')))[0])
    record('main_write', refused('write_file', dict(path=str(root / 'greeting.txt'), content='x')))
    record('main_shell', host('bash', dict(command='pwd'))[0])
    record('main_denied', refused('bash', dict(command='psql -c 1')))
    plan = fold('create_task_plan', dict(
        candidate=dict(name='greet', expected_version=0, request_key='greet-0', summary='Greet the readers.'),
        tasks=[dict(key='readers', title='Greet the readers', description='Write a greeting for the readers.',
                    labels=['web'])]))
    record('plan', plan['state'])
    record('human_plan', as_human('/api/v1/projects/app/main/plans/greet/versions/1/decision',
                                  dict(action='approve_and_publish', expected_human='dev')))
    record('human_token', as_human('/api/v1/tokens', dict(human='dev')))
    fold('start_worker', dict(role='area_lead', area='web', name='web-lead'))
    record('before_open', refused_hint('write_file', dict(path=str(root / '.fold/ws/main/greeting.txt'), content='x')))
    opened = fold('open_main_workspace', {})
    ws = str(root / opened['path'])
    assert 'wrote' in host('write_file', dict(path=ws + '/greeting.txt', content='Hello, fold!\n'))[0]
    record('main_ws_shell', shell('cat greeting.txt', ws))
    changes = fold('record_changes', dict(ws=opened['workspace'], message='Greet fold'))
    record('submitted', fold('submit_main_change', dict(changeset=changes['changeset'], message='Greet fold'))['result'])
    record('after_submit', refused_hint('write_file', dict(path=ws + '/late.txt', content='x')))

def main_work(message):
    assert message.startswith('fold:\n'), message
    mode = (home / 'worker-mode').read_text().strip()
    try:
        if 'Call write_handoff now' in message:
            fold('write_handoff', dict(text='Lead note: the greeting task waits for its worker.'))
            # The next session's requests no longer fill the context.
            (home / 'omp-scale').unlink(missing_ok=True)
        elif mode == 'main' and not (home / 'main-started').exists():
            (home / 'main-started').write_text(session)
            direct_change()
    except Aborted:
        return 'aborted'
    assistant('stop', dict(type='text', text='Done.'))
    return 'completed'

if worker:
    prompt = Path(option('--append-system-prompt')).read_text()
    root = Path(re.search(r'The project folder, fold main, is `([^`]+)`', prompt).group(1))
    assert root.is_absolute() and '# Your folders' in prompt
# A lead's or the main agent's prompt starts with its role's launch prompt.
review_lead = worker and prompt.startswith('# Review lead')
lead = review_lead or (worker and prompt.startswith('# Area lead'))
main_seat = worker and prompt.startswith('# Main agent')

send('ready', protocolVersion=1, supportedProtocolVersions=[1, 2],
     maxFrameBytes=1 << 20, maxReassembledFrameBytes=64 << 20)
level = None
while True:
    req = receive()
    cmd = req['type']
    if cmd == 'negotiate_protocol':
        respond(req, protocolVersion=req['protocolVersion'])
    elif cmd == 'open_session':
        session = req['sessionId']
        assert session and req['sessionDir'] == option('--session-dir')
        saved = Path(req['sessionDir']) / ('fixture-' + session)
        resumed = saved.exists()
        # The native runtime cancels a resume in another working directory.
        location = saved.with_suffix('.location')
        if resumed:
            assert location.read_text() == str(Path.cwd())
        else:
            location.write_text(str(Path.cwd()))
        count = int(saved.read_text()) if resumed else 0
        respond(req, cancelled=False, sessionId=session, resumed=resumed)
    elif cmd == 'set_event_filter':
        respond(req, events=req['events'])
    elif cmd == 'set_thinking_level':
        level = req['level']
        with (home / 'thinking-levels').open('a') as levels:
            levels.write(level + '\n')
        respond(req)
    elif cmd == 'set_host_tools':
        tools = req['tools']
        names = [t['name'] for t in tools]
        if main_seat:
            assert {'read_file', 'glob', 'grep', 'write_file', 'edit_file', 'bash', 'create_task_plan',
                    'start_worker', 'open_main_workspace', 'record_changes', 'submit_main_change',
                    'change_shared_file', 'wait_for_events', 'write_handoff', 'get_inbox', 'send_message'} <= set(names), names
            assert not {'register_agent', 'task', 'eval', 'lsp'} & set(names), names
            bash = next(t for t in tools if t['name'] == 'bash')
            assert 'It runs in the project folder' in bash['description'], bash
        elif review_lead:
            assert {'read_file', 'glob', 'grep', 'bash', 'list_proposals', 'start_worker',
                    'wait_for_events', 'write_handoff', 'get_inbox', 'send_message',
                    'acknowledge_message'} <= set(names), names
            assert not {'write_file', 'edit_file', 'register_agent', 'run_checks',
                        'create_workspace', 'create_task_plan', 'task', 'eval', 'lsp'} & set(names), names
        elif lead:
            assert {'read_file', 'glob', 'grep', 'bash', 'create_task_plan', 'start_worker',
                    'wait_for_events', 'write_handoff', 'get_inbox', 'send_message',
                    'acknowledge_message'} <= set(names), names
            assert not {'write_file', 'edit_file', 'register_agent', 'run_checks', 'task',
                        'eval', 'lsp'} & set(names), names
        elif worker:
            assert {'read_file', 'glob', 'grep', 'write_file', 'edit_file', 'bash', 'create_workspace',
                    'record_changes', 'run_checks', 'wait_for_events', 'create_proposal',
                    'update_proposal', 'get_task'} <= set(names), names
            assert not {'register_agent', 'task', 'eval', 'lsp'} & set(names), names
        else:
            assert set(names) == {'get_proposal', 'get_proposal_diff', 'create_review_checkout',
                                  'submit_review_fix', 'submit_review', 'get_inbox', 'send_message',
                                  'acknowledge_message', 'read_file', 'glob', 'grep', 'write_file',
                                  'edit_file', 'bash'}, names
            assert all('reviewer_session' not in t['parameters']['properties'] for t in tools)
        respond(req, toolNames=names)
    elif cmd == 'get_state':
        # omp 19.8.6 takes the active tool name `search` as its own `grep`, so a host tool named search never becomes active.
        respond(req, sessionId=session, dumpTools=[t for t in tools if t['name'] != 'search'], isSettled=True,
                hasPendingAsyncWork=False, queuedMessageCount=0, autoCompactionEnabled=False,
                model=dict(provider=provider, id=model, api='openai-codex-responses',
                           baseUrl='https://chatgpt.com/backend-api'),
                **({'thinkingLevel': level} if level else {}))
    elif cmd == 'get_session_stats':
        saved.write_text(str(count))
        respond(req, sessionId=session, tokens=usage(count), cost=count/1000)
    elif cmd == 'abort' and worker:
        # A stop between two prompts of one turn finds omp settled.
        respond(req)
        send('session_settled')
    elif cmd == 'prompt' and worker:
        with (home / 'prompts').open('a') as prompts:
            prompts.write(json.dumps(dict(session=session, resumed=resumed, process=os.getpid(),
                                          message=req['message'])) + '\n')
        respond(req, agentInvoked=True)
        status = main_work(req['message']) if main_seat else lead_work(req['message']) if lead else work(req['message'])
        if status == 'error':
            send('prompt_result', id=req['id'], agentInvoked=True, status=status,
                 error='prompt is too long: 250000 tokens > 200000 maximum')
        else:
            send('prompt_result', id=req['id'], agentInvoked=True, status=status)
        send('session_settled')
    elif cmd == 'prompt':
        # Every review turn omp receives, so a test can count deliveries across processes.
        with (home / 'prompts').open('a') as prompts:
            prompts.write(' '.join(re.match(r'fold review: (P-\d+) version (\d+)\.', req['message']).groups()
                                   + (session, 'resumed' if resumed else 'fresh')) + '\n')
        respond(req, agentInvoked=True)
        mode = home / 'worker-mode'
        fixing = mode.exists() and mode.read_text().strip() == 'review-lead'
        status = fix_review(req['message']) if fixing else review(req['message'])
        send('prompt_result', id=req['id'], agentInvoked=True, status=status)
        send('session_settled')
    else:
        raise AssertionError(cmd)
"#;

const CONFIG: &str = r#"
account = "writer"
[accounts]
openai-codex = "checker"
[roles.area_lead]
model = "fold-dev-stub"
[roles.review_lead]
model = "fold-dev-stub"
[roles.task_worker]
model = "fold-dev-stub"
[roles.reviewer]
runtime = "omp"
model = "openai-codex/gpt-review-test"
"#;

pub(crate) const CHECKS: &str = r#"[[check]]
name = "greeting"
stage = "proposal"
run = "test -s greeting.txt"

[[check]]
name = "recipient"
stage = "integration"
run = '''read -r line < greeting.txt && [ "$line" = 'Hello, fold!' ]'''
"#;

pub(crate) fn fld(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fld"));
    // Never append the invoking PATH. Do not let a login shell replace this
    // PATH or HOME, even if a fixture executable is missing or fails.
    cmd.current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::join_paths([home.join("bin")]).unwrap())
        .env("SHELL", "/bin/false")
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("FOLD_HUMAN", "dev")
        .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|value| ("LLVM_PROFILE_FILE", value)))
        .stdin(Stdio::null());
    cmd
}

pub(crate) struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(pid) = Pid::from_raw(self.0.id().try_into().unwrap()) {
            let _ = kill_process(pid, Signal::TERM);
        }
        let _ = self.0.wait();
    }
}

/// `fld serve` on the host in `home`, once its socket accepts. Drop the previous daemon first: a second one waits for the host's lock.
pub(crate) async fn serve(home: &Path) -> Daemon {
    let daemon = Daemon(
        fld(home)
            .arg("serve")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let socket = home.join("run/fold/fold.sock");
    eventually(WAIT, async || {
        tokio::net::UnixStream::connect(&socket).await.map(drop)
    })
    .await;
    daemon
}

pub(crate) async fn get(api: &DaemonClient, path: &str) -> Value {
    let response = api
        .request(Method::GET, &format!("/api/v1/projects/app{path}"), None)
        .await
        .unwrap();
    assert!(response.is_success(), "{path}: {response:?}");
    response.body
}

pub(crate) fn script(root: &Path, name: &str, turns: &Value) {
    let path = root.join(".fold/dev-stub").join(format!("{name}.json"));
    fs::write(path, json!({"turns": turns}).to_string()).unwrap();
}

fn author(root: &Path, task: &str) {
    let intent = |recipient: &str| {
        json!({"summary": format!("Greet {recipient}."), "parts": [{
            "name": "Greeting", "does": format!("Say hello to {recipient}."), "files": ["greeting.txt"]
        }]})
    };
    script(
        root,
        "builder",
        &json!([
            {"steps": [
                {"call": {"tool": "create_workspace", "arguments": {"task": task}, "save": {"ws": "/workspace", "dir": "/path"}}},
                {"write": {"path": "${dir}/greeting.txt", "text": "Hello, world!\n"}},
                {"call": {"tool": "record_changes", "arguments": {"ws": "${ws}", "message": "Greet world"}}},
                {"call": {"tool": "create_proposal", "arguments": {"task": task, "title": "Add greeting", "intent": intent("world"), "evidence": "Greeting file added."}}}
            ]},
            {"when": "changes requested", "steps": [
                {"call": {"tool": "get_task", "arguments": {"id": task}, "save": {"proposal": "/proposal/id"}}},
                {"write": {"path": "${dir}/greeting.txt", "text": "Hello, fold!\n"}},
                {"call": {"tool": "record_changes", "arguments": {"ws": "${ws}", "message": "Greet fold"}}},
                {"call": {"tool": "update_proposal", "arguments": {"id": "${proposal}", "intent": intent("fold"), "evidence": "Corrected the recipient."}}}
            ]}
        ]),
    );
}

pub(crate) fn worker<'a>(view: &'a Value, name: &str) -> &'a Value {
    view["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("missing {name}: {view}"))
}

/// A host and project whose review lead has just assigned the reviewer `inspector`, on an omp that reports `version`.
pub(crate) struct Assigned {
    pub(crate) daemon: Option<Daemon>,
    pub(crate) _dir: TempDir,
    pub(crate) home: std::path::PathBuf,
    pub(crate) api: DaemonClient,
    pub(crate) main: Session,
    pub(crate) task: String,
    pub(crate) proposal: String,
}

async fn assigned(version: &str) -> Assigned {
    assigned_on(version, Login::Checker).await
}

/// The login the reviewer runs on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Login {
    /// The omp login `checker` of OpenAI Codex.
    Checker,
    /// omp's own login, which the provider refuses until a new `omp login`.
    Own,
    /// The omp login of the Anthropic account `writer`, whose Claude Code token the author runs on.
    Shared,
}

pub(crate) async fn assigned_on(version: &str, login: Login) -> Assigned {
    let own = login == Login::Own;
    let dir = TempDir::new().unwrap();
    let home = dir.path().canonicalize().unwrap();
    for path in ["bin", "app", "run", "config/fold"] {
        fs::create_dir_all(home.join(path)).unwrap();
    }
    if own {
        omp_login(&home, "1");
    }
    fs::write(
        home.join("config/fold/daemon.toml"),
        "listen = '127.0.0.1:0'\n",
    )
    .unwrap();
    fs::write(home.join("omp-version"), version).unwrap();
    for (name, body) in [("omp", OMP), ("claude", CLAUDE)] {
        let path = home.join("bin").join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut add = fld(&home)
        .args(["account", "add", "writer"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    add.stdin
        .take()
        .unwrap()
        .write_all(b"sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n")
        .unwrap();
    assert!(add.wait().unwrap().success());
    let (name, provider) = if login == Login::Shared {
        fs::write(home.join("omp-provider"), "anthropic").unwrap();
        ("writer", "anthropic")
    } else {
        ("checker", "openai-codex")
    };
    let linked = fld(&home)
        .args([
            "account",
            "link",
            name,
            "--provider",
            provider,
            "--profile",
            "review",
        ])
        .output()
        .unwrap();
    assert!(linked.status.success(), "{linked:?}");

    let socket = home.join("run/fold/fold.sock");
    let daemon = serve(&home).await;
    let root = home.join("app");
    fs::write(root.join("fold-checks.toml"), CHECKS).unwrap();
    let init = fld(&home).current_dir(&root).arg("init").output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let config = match login {
        Login::Checker => CONFIG.to_owned(),
        Login::Own => CONFIG.replace("[accounts]\nopenai-codex = \"checker\"\n", ""),
        Login::Shared => CONFIG
            .replace("[accounts]\nopenai-codex = \"checker\"\n", "")
            .replace(MODEL, SHARED_MODEL),
    };
    fs::write(root.join(".fold/config.toml"), config).unwrap();
    fs::create_dir(root.join(".fold/dev-stub")).unwrap();
    let main = Session::connect_main(&socket, &root, "main").await;
    let api = DaemonClient::new(ClientConfig::running(socket), Some("dev".to_owned()));
    main.ok("create_label", json!({"name": "web", "color": "slate"}))
        .await;
    main.ok("define_area", json!({"name": "web", "label": "web"}))
        .await;
    let task = main.ok("create_task", json!({"title": "Greet fold", "description": "Write Hello, fold! to greeting.txt.", "labels": ["web"]})).await;
    let task = task["id"].as_str().unwrap().to_owned();
    author(&root, &task);
    script(
        &root,
        "build-lead",
        &json!([{"steps": [{"call": {"tool": "start_worker", "arguments": {
            "role": "task_worker", "name": "builder", "tasks": [&task]
        }}}]}]),
    );
    main.ok(
        "start_worker",
        json!({"role": "area_lead", "area": "web", "name": "build-lead"}),
    )
    .await;
    let proposal = eventually(WAIT, async || {
        let current = get(&api, &format!("/tasks/{task}")).await;
        current["proposal"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(current)
    })
    .await;
    let path = format!("/proposals/{proposal}");
    let initial = get(&api, &path).await;
    assert_eq!(initial["summary"]["author"], "builder");
    assert!(initial["review_claim"].is_null());
    script(
        &root,
        "review-lead",
        &json!([{"steps": [{"call": {"tool": "start_worker", "arguments": {
            "role": "reviewer", "name": "inspector", "proposals": [proposal]
        }}}]}]),
    );
    main.ok(
        "start_worker",
        json!({"role": "review_lead", "name": "review-lead"}),
    )
    .await;
    Assigned {
        daemon: Some(daemon),
        _dir: dir,
        home,
        api,
        main,
        task,
        proposal,
    }
}

/// What `omp login` leaves in omp's own folder: a new store renamed into place, private to the user.
pub(crate) fn omp_login(home: &Path, credential: &str) {
    let agent = home.join(".omp/agent");
    for folder in [home.join(".omp"), agent.clone()] {
        fs::create_dir_all(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
    // The person's own settings beside the login, which the fake omp must never be pointed at.
    fs::write(agent.join("config.yml"), "retry:\n  maxRetries: 7\n").unwrap();
    let fresh = agent.join("agent.db.new");
    fs::write(&fresh, credential).unwrap();
    fs::set_permissions(&fresh, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&fresh, agent.join("agent.db")).unwrap();
}

#[tokio::test]
async fn a_reviewer_waiting_for_omps_own_login_starts_again_on_a_new_omp_login() {
    let run = assigned_on("omp/19.8.2", Login::Own).await;
    let view = eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        let waits = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["name"] == "inspector" && w["waits_for"] == "login");
        if waits { Ok(view) } else { Err(view) }
    })
    .await;
    let waiting = worker(&view, "inspector");
    assert_eq!(waiting["route"]["account"], "default");
    assert_eq!(waiting["route"]["runtime"], "omp");
    assert!(!run.home.join("ready-interrupt").exists());

    // A store that holds no login keeps the wait: a start would fail the reviewer.
    omp_login(&run.home, "x");
    eventually(WAIT, async || {
        fs::read_to_string(run.home.join("signed-out-checks"))
            .map(drop)
            .map_err(|error| error.kind())
    })
    .await;
    let view = get(&run.api, "/workers").await;
    let still = worker(&view, "inspector");
    assert_eq!(still["waits_for"], "login", "{view}");
    assert_eq!(still["route"]["running"], true, "{view}");

    omp_login(&run.home, "2");
    eventually(WAIT, async || {
        let errors = fs::read_to_string(run.home.join("rpc.errors")).unwrap();
        assert!(errors.is_empty(), "{errors}");
        let view = get(&run.api, "/workers").await;
        assert_ne!(worker(&view, "inspector")["state"], "failed", "{view}");
        if run.home.join("ready-interrupt").exists() {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    let view = get(&run.api, "/workers").await;
    let reviewing = worker(&view, "inspector");
    assert_eq!(reviewing["route"]["account"], "default");
    assert_eq!(reviewing["route"]["running"], true);
    assert_eq!(
        reviewing["planned_destination"],
        json!({"api": "openai-codex-responses", "base_url": "https://chatgpt.com/backend-api"})
    );
}

#[tokio::test]
async fn a_claude_code_author_and_an_omp_reviewer_each_run_on_their_own_login_of_one_account() {
    let run = assigned_on("omp/19.8.2", Login::Shared).await;
    eventually(WAIT, async || {
        let errors = fs::read_to_string(run.home.join("rpc.errors")).unwrap();
        assert!(errors.is_empty(), "{errors}");
        let view = get(&run.api, "/workers").await;
        assert!(
            !view["workers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["state"] == "failed"),
            "{view}"
        );
        if run.home.join("ready-interrupt").exists() {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    let view = get(&run.api, "/workers").await;
    let author = worker(&view, "builder");
    assert_eq!(author["route"]["runtime"], "claude");
    assert_eq!(author["route"]["account"], "writer");
    let reviewer = worker(&view, "inspector");
    assert_eq!(reviewer["route"]["runtime"], "omp");
    assert_eq!(reviewer["route"]["account"], "writer");
    assert_eq!(reviewer["route"]["model"], SHARED_MODEL);
    assert_eq!(reviewer["route"]["running"], true);
    let anthropic = view["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["provider"] == "anthropic")
        .unwrap();
    assert_eq!(anthropic["account"], "writer");
    assert_eq!(anthropic["runtimes"], json!(["claude", "omp"]));
    let writer = anthropic["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["name"] == "writer")
        .unwrap_or_else(|| panic!("{anthropic}"));
    assert_eq!(
        (&writer["runtimes"], &writer["usable"]),
        (&json!(["claude", "omp"]), &json!(true)),
        "{anthropic}"
    );
}

/// An omp reviewer waits on omp's own login while a Claude Code account is selected and usable. fold moves it to no other runtime or login by itself; a person changes the reviewer role, and only Continue with current role settings moves the waiting assignment, in a fresh Claude Code session that keeps its review claim.
#[tokio::test]
async fn a_waiting_omp_reviewer_moves_to_claude_code_only_when_a_person_continues_it() {
    let run = assigned_on("omp/19.8.2", Login::Own).await;
    let waits = |view: &Value| {
        view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["name"] == "inspector" && w["waits_for"] == "login")
    };
    let view = eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        if waits(&view) { Ok(view) } else { Err(view) }
    })
    .await;
    let waiting = worker(&view, "inspector").clone();
    let session = waiting["session_id"].as_str().unwrap().to_owned();
    assert_eq!(waiting["route"]["runtime"], "omp");
    let prompts = fs::read_to_string(run.home.join("prompts")).unwrap_or_default();
    // The selected Claude Code account is an alternative, but no switch happens without a person.
    assert_eq!(view["account"]["account"], "writer");
    script(&run.home.join("app"), "inspector", &json!([]));

    let request = async |method: Method, path: &str, body: Value| {
        run.api
            .request(method, &format!("/api/v1/projects/app{path}"), Some(&body))
            .await
            .unwrap()
    };
    let roles = request(
        Method::PUT,
        "/agent-settings",
        json!({"roles": [{
            "role": "reviewer", "runtime": "claude", "model": "fold-dev-stub",
            "expected_runtime": "omp", "expected_model": MODEL, "expected_account": "writer",
        }], "confirm_provider_change": true}),
    )
    .await;
    assert!(roles.is_success(), "{roles:?}");
    let view = get(&run.api, "/workers").await;
    let kept = worker(&view, "inspector");
    assert_eq!(
        kept["planned_runtime"], "omp",
        "a role change moves no assignment"
    );
    assert_eq!(kept["session_id"], session.as_str());
    assert!(waits(&view), "{view}");

    let moved = request(
        Method::POST,
        "/workers/inspector/apply-settings",
        json!({
            "expected_session": session, "expected_runtime": "claude",
            "expected_model": "fold-dev-stub", "expected_account": "writer",
        }),
    )
    .await;
    assert!(moved.is_success(), "{moved:?}");
    let view = eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        let row = worker(&view, "inspector");
        assert_ne!(row["state"], "failed", "{view}");
        if row["route"]["runtime"] == "claude" && row["route"]["running"] == true {
            Ok(view)
        } else {
            Err(view)
        }
    })
    .await;
    let row = worker(&view, "inspector");
    assert_eq!(row["planned_runtime"], "claude");
    assert_eq!(row["route"]["account"], "writer");
    assert_ne!(row["session_id"], session.as_str(), "a fresh session");
    let previous = row["previous_sessions"].as_array().unwrap();
    assert_eq!(previous.last().unwrap()["session_id"], session.as_str());
    assert_eq!(previous.last().unwrap()["runtime"], "omp");
    let proposal = get(&run.api, &format!("/proposals/{}", run.proposal)).await;
    assert_eq!(
        proposal["review_claim"]["holder"], "inspector",
        "{proposal}"
    );
    assert_eq!(proposal["reviews"], json!([]), "no verdict was repeated");
    assert_eq!(
        fs::read_to_string(run.home.join("prompts")).unwrap_or_default(),
        prompts,
        "omp got no further turn"
    );
}

#[tokio::test]
async fn an_omp_older_than_the_minimum_never_reviews() {
    let run = assigned("omp/19.8.1").await;
    let path = format!("/proposals/{}", run.proposal);
    eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        let failed = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["name"] == "inspector" && w["state"] == "failed");
        if failed { Ok(()) } else { Err(view) }
    })
    .await;
    let view = get(&run.api, "/workers").await;
    assert_eq!(
        worker(&view, "inspector")["failed_reason"],
        fold_core::roles::OMP_UNSUPPORTED
    );
    assert_eq!(get(&run.api, &path).await["reviews"], json!([]));
    assert!(!run.home.join("ready-interrupt").exists());
}

#[tokio::test]
async fn supervised_omp_reviews_the_authors_revision_and_only_the_current_version_integrates() {
    // Any release after the minimum runs, here a later minor version.
    let Assigned {
        daemon: _daemon,
        _dir,
        home,
        api,
        main,
        task,
        proposal,
    } = assigned("omp/19.9.0").await;
    let task = task.as_str();
    let path = format!("/proposals/{proposal}");
    let mut first_assignment = None;
    for (version, step) in [(1, "interrupt"), (1, "1"), (2, "2")] {
        // No second dispatch: fold must return the updated proposal to the
        // holder of the original claim and rebind its private MCP authority.
        let ready = home.join(format!("ready-{step}"));
        let session = eventually(WAIT, async || {
            let errors = fs::read_to_string(home.join("rpc.errors")).unwrap();
            assert!(errors.is_empty(), "{errors}");
            if let Ok(session) = fs::read_to_string(&ready) {
                return Ok(session);
            }
            let view = get(&api, "/workers").await;
            assert!(
                !view["workers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|w| w["state"] == "failed"),
                "{view}"
            );
            Err(view)
        })
        .await;
        let view = get(&api, "/workers").await;
        let writer = worker(&view, "builder");
        assert_eq!(writer["route"]["runtime"], "claude");
        assert_eq!(writer["route"]["account"], "writer");
        assert_eq!(writer["tasks"], json!([task]));
        let reviewer = worker(&view, "inspector");
        assert_eq!(reviewer["role"], "reviewer");
        assert_eq!(reviewer["started_by"], "review-lead");
        assert_eq!(reviewer["proposals"], json!([proposal]));
        assert_eq!(reviewer["session_id"], session);
        assert_eq!(reviewer["route"]["running"], true);
        assert_eq!(reviewer["route"]["runtime"], "omp");
        assert_eq!(reviewer["route"]["account"], "checker");
        assert_eq!(reviewer["route"]["model"], MODEL);
        let pending = get(&api, &path).await;
        assert_eq!(pending["summary"]["state"], "open");
        assert_eq!(pending["summary"]["current_version"], version);
        assert_eq!(pending["review_claim"]["holder"], "inspector");
        assert_eq!(pending["review_claim"]["stale"], false);
        let assignment = (&session, &pending["review_claim"]["claimed_at"]);
        if let Some((original, claimed_at)) = &first_assignment {
            assert_eq!(assignment, (original, claimed_at));
        } else {
            first_assignment = Some((
                session.clone(),
                pending["review_claim"]["claimed_at"].clone(),
            ));
        }
        assert_eq!(pending["reviews"].as_array().unwrap().len(), version - 1);
        assert!(
            pending["checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|run| run["stage"] == "proposal" && run["state"] == "passed")
        );
        let (failed, refusal) = main
            .call(
                "submit_review",
                json!({
                    "id": proposal, "version": version, "reviewer_session": session,
                    "verdict": "approve", "body": "Not the worker's own connection."
                }),
            )
            .await;
        assert!(failed, "{refusal}");
        assert_eq!(refusal["error"]["code"], "worker_peer_refused");
        if step == "interrupt" {
            // The first worker is waiting inside its native prompt, after a
            // successful read. Pause must abort it without deciding the review.
            main.ok("pause_project", json!({})).await;
            assert_eq!(fs::read_to_string(home.join("aborted")).unwrap(), session);
            let paused = get(&api, "/workers").await;
            assert_eq!(worker(&paused, "inspector")["route"]["running"], false);
            assert_eq!(get(&api, &path).await["reviews"], json!([]));
            let paused_cost = get(&api, "/cost").await;
            assert!(
                paused_cost["measurements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| {
                        row["worker"] == "inspector"
                            && row["proposal_version"] == 1
                            && row["turns"] == 0
                            && row["interrupted"] == 1
                            && row["cost_reports"] == 1
                            && row["cost_micro_usd"] == 3000
                    }),
                "{paused_cost}"
            );
            main.ok("resume_project", json!({})).await;
        } else {
            if version == 2 {
                // The fake omp settles v2's turn only once the test has sent the reviewer a message, so the message can reach fold while it stops the reviewer after its last verdict.
                fs::write(home.join("settle-after-2"), []).unwrap();
            }
            fs::write(home.join(format!("go-{version}")), []).unwrap();
        }
    }

    // A message that reaches the reviewer while fold stops it after its last verdict, with no version owed to it, neither keeps it running nor stays unserved.
    eventually(WAIT, async || {
        let detail = get(&api, &path).await;
        if detail["reviews"].as_array().unwrap().len() == 2 {
            Ok(())
        } else {
            Err(detail)
        }
    })
    .await;
    main.ok(
        "send_message",
        json!({"to": ["inspector"], "body": "Is the greeting final?"}),
    )
    .await;
    fs::write(home.join("added-3"), []).unwrap();
    eventually(WAIT, async || {
        let mut conn = SqliteConnectOptions::new()
            .filename(home.join("app/.fold/fold.db"))
            .read_only(true)
            .connect()
            .await
            .unwrap();
        let served: Vec<bool> = sqlx::query_scalar(
            "SELECT r.delivered_at IS NOT NULL OR r.acked_at IS NOT NULL OR r.forwarded_at IS NOT NULL
             FROM message_recipients r JOIN messages m ON m.id = r.message_id
             JOIN workers w ON w.id = r.worker_id
             WHERE w.name = 'inspector' AND m.body = 'Is the greeting final?'",
        )
        .fetch_all(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();
        let view = get(&api, "/workers").await;
        let stopped = worker(&view, "inspector")["state"] == "stopped";
        if stopped && served == [true] {
            Ok(())
        } else {
            Err((served, view))
        }
    })
    .await;

    let detail = eventually(WAIT, async || {
        let detail = get(&api, &path).await;
        if detail["summary"]["state"] == "integrated" {
            Ok(detail)
        } else {
            Err(detail)
        }
    })
    .await;
    assert_eq!(detail["task_status"], "done");
    assert_eq!(detail["summary"]["current_version"], 2);
    assert_eq!(detail["versions"][1]["created_by"], "builder");
    let reviews = detail["reviews"].as_array().unwrap();
    assert_eq!(reviews.len(), 2);
    assert!(
        reviews
            .iter()
            .all(|r| r["reviewer"] == "inspector" && r["kept_from"].is_null())
    );
    assert_eq!(reviews[0]["version"], 1);
    assert_eq!(reviews[0]["verdict"], "request_changes");
    assert_eq!(reviews[0]["body"], "greeting.txt:1: name fold, not world.");
    assert_eq!(reviews[1]["version"], 2);
    assert_eq!(reviews[1]["verdict"], "approve");
    assert_eq!(reviews[1]["body"], "Greeting matches the task.");
    assert!(
        detail["checks"].as_array().unwrap().iter().any(|run| {
            run["stage"] == "integration"
                && run["version"] == 2
                && run["state"] == "passed"
                && run["results"][0]["name"] == "recipient"
                && run["results"][0]["outcome"] == "passed"
        }),
        "{detail}"
    );
    // A verdict commits before the RPC turn settles. Wait for the duplicate
    // rejection and the real supervisor's version-specific accounting too.
    eventually(WAIT, async || {
        let view = get(&api, "/workers").await;
        let reviewer = worker(&view, "inspector");
        if reviewer["state"] == "stopped" && reviewer["turns"] == 2 {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    let errors = fs::read_to_string(home.join("rpc.errors")).unwrap();
    assert!(errors.is_empty(), "{errors}");
    let cost = get(&api, "/cost").await;
    // Each native assistant message costs a synthetic $0.001: three
    // interrupted on v1 and six more for each completed review. A resumed
    // cumulative total must not count the same prompt again.
    for (version, interrupted, micro_usd) in [(1, 1, 9000), (2, 0, 6000)] {
        assert!(
            cost["measurements"].as_array().unwrap().iter().any(|row| {
                row["worker"] == "inspector"
                    && row["runtime"] == "omp"
                    && row["phase"] == "review"
                    && row["proposal"] == proposal
                    && row["proposal_version"] == version
                    && row["turns"] == 1
                    && row["interrupted"] == interrupted
                    && row["token_reports"] == 1
                    && row["cost_reports"] == 1 + interrupted
                    && row["cost_micro_usd"] == micro_usd
            }),
            "{cost}"
        );
    }
}

const WORKER_CONFIG: &str = r#"
account = "writer"
deny_commands = ["Bash(psql:*)"]
[accounts]
openai-codex = "checker"
[roles.area_lead]
model = "fold-dev-stub"
[roles.review_lead]
model = "fold-dev-stub"
[roles.reviewer]
model = "fold-dev-stub"
[roles.task_worker]
runtime = "omp"
model = "openai-codex/gpt-review-test"
"#;

/// The programs the omp task worker's shell commands run: its PATH, like fld's here, is the host's `bin` alone.
const SHELL_PROGRAMS: [&str; 6] = ["sh", "cat", "ln", "setsid", "env", "sleep"];

/// A host and project whose area lead has just started the omp task worker `builder` on the task, with the fake omp's worker `mode`: `build` makes and revises the greeting, `boundary` tries the calls fold must refuse.
pub(crate) struct Building {
    _daemon: Daemon,
    pub(crate) _dir: TempDir,
    pub(crate) home: std::path::PathBuf,
    pub(crate) root: std::path::PathBuf,
    pub(crate) api: DaemonClient,
    pub(crate) main: Session,
    pub(crate) task: String,
}

pub(crate) async fn building(mode: &str) -> Building {
    building_with(mode, &[]).await
}

/// [`building`] with `files` written into the host folder first, each as `(name, text)`, for the fake omp to read.
pub(crate) async fn building_with(mode: &str, files: &[(&str, &str)]) -> Building {
    let run = project(mode, files, WORKER_CONFIG, CHECKS).await;
    script(
        &run.root,
        "build-lead",
        &json!([{"steps": [{"call": {"tool": "start_worker", "arguments": {
            "role": "task_worker", "name": "builder", "tasks": [&run.task]
        }}}]}]),
    );
    run.main
        .ok(
            "start_worker",
            json!({"role": "area_lead", "area": "web", "name": "build-lead"}),
        )
        .await;
    run
}

const LEAD_CONFIG: &str = r#"
account = "writer"
deny_commands = ["Bash(psql:*)"]
[accounts]
openai-codex = "checker"
[roles.area_lead]
runtime = "omp"
model = "openai-codex/gpt-review-test"
[roles.review_lead]
model = "fold-dev-stub"
[roles.reviewer]
model = "fold-dev-stub"
[roles.task_worker]
model = "fold-dev-stub"
"#;

/// A host and project whose main agent has just started the omp area lead `web-lead` of the area `web`, with the fake omp's lead `mode`: `lead` starts the Claude Code task worker `builder` on the task and holds its first turn until the test writes `lead-go`, `lead-handoff` only reads its inbox and writes the hand-off note fold asks for, `lead-refull` does the same while every session's requests fill the context, and `lead-overflow` ends its first turn with a request that no longer fits the model. `files` are written into the host folder first, each as `(name, text)`.
pub(crate) async fn leading(mode: &str, files: &[(&str, &str)]) -> Building {
    let run = project(mode, files, LEAD_CONFIG, CHECKS).await;
    fs::write(run.home.join("lead-task"), &run.task).unwrap();
    script(
        &run.root,
        "builder",
        &json!([{"steps": [
            {"call": {"tool": "create_workspace", "arguments": {"task": &run.task}, "save": {"ws": "/workspace", "dir": "/path"}}},
            {"write": {"path": "${dir}/greeting.txt", "text": "Hello, fold!\n"}},
            {"call": {"tool": "record_changes", "arguments": {"ws": "${ws}", "message": "Greet fold"}}},
            {"call": {"tool": "create_proposal", "arguments": {"task": &run.task, "title": "Add greeting", "intent": {
                "summary": "Greet fold.",
                "parts": [{"name": "Greeting", "does": "Say hello to fold.", "files": ["greeting.txt"]}]
            }, "evidence": "Greeting file added."}}}
        ]}]),
    );
    run.main
        .ok(
            "start_worker",
            json!({"role": "area_lead", "area": "web", "name": "web-lead"}),
        )
        .await;
    run
}

/// The config of a project whose review lead runs on omp, and whose reviewers run on `reviewer`, the runtime and model lines of their role.
fn review_lead_config(reviewer: &str) -> String {
    format!(
        r#"
account = "writer"
[accounts]
openai-codex = "checker"
[roles.area_lead]
model = "fold-dev-stub"
[roles.review_lead]
runtime = "omp"
model = "openai-codex/gpt-review-test"
[roles.reviewer]
{reviewer}
[roles.task_worker]
model = "fold-dev-stub"
"#
    )
}

/// The omp reviewer's runtime and model lines for [`review_lead_config`].
pub(crate) const OMP_REVIEWER: &str = "runtime = \"omp\"\nmodel = \"openai-codex/gpt-review-test\"";
/// A Claude Code reviewer's model line for [`review_lead_config`].
pub(crate) const CLAUDE_REVIEWER: &str = "model = \"fold-dev-stub\"";

/// Checks without a proposal stage, so a reviewer's fix becomes the next version at once.
pub(crate) const INTEGRATION_CHECKS: &str = r#"[[check]]
name = "recipient"
stage = "integration"
run = "read -r line < greeting.txt && [ \"$line\" = 'Hello, fold!' ]"
"#;

/// A host and project where the main agent has started the omp review lead `review-lead` with the fake omp's lead `mode`, as [`leading`] starts an area lead, and nothing else runs.
pub(crate) async fn reviewing_lead(mode: &str, files: &[(&str, &str)]) -> Building {
    let run = project(
        mode,
        files,
        &review_lead_config(CLAUDE_REVIEWER),
        INTEGRATION_CHECKS,
    )
    .await;
    run.main
        .ok(
            "start_worker",
            json!({"role": "review_lead", "name": "review-lead"}),
        )
        .await;
    run
}

/// A host and project where the Claude Code task worker `builder`, which the Claude Code lead `build-lead` started, has opened a proposal that writes `greeting` to greeting.txt, and the main agent has then started the omp review lead `review-lead` in the fake omp's mode `review-lead`: it gives the proposal to the reviewer `inspector`, which runs on `reviewer` ([`OMP_REVIEWER`] or [`CLAUDE_REVIEWER`]). An omp inspector fixes the greeting to name fold in its review checkout and approves its fix; `inspector_script` is the steps of a Claude Code one. `checks` is the project's fold-checks.toml, whose integration check passes when the greeting names fold. Returns the run and the proposal.
pub(crate) async fn reviewed(
    reviewer: &str,
    greeting: &str,
    inspector_script: &Value,
    checks: &str,
) -> (Building, String) {
    let run = project("review-lead", &[], &review_lead_config(reviewer), checks).await;
    script(
        &run.root,
        "build-lead",
        &json!([{"steps": [{"call": {"tool": "start_worker", "arguments": {
            "role": "task_worker", "name": "builder", "tasks": [&run.task]
        }}}]}]),
    );
    script(
        &run.root,
        "builder",
        &json!([{"steps": [
            {"call": {"tool": "create_workspace", "arguments": {"task": &run.task}, "save": {"ws": "/workspace", "dir": "/path"}}},
            {"write": {"path": "${dir}/greeting.txt", "text": format!("{greeting}\n")}},
            {"call": {"tool": "record_changes", "arguments": {"ws": "${ws}", "message": "Add the greeting"}}},
            {"call": {"tool": "create_proposal", "arguments": {"task": &run.task, "title": "Add greeting", "intent": {
                "summary": "Greet in greeting.txt.",
                "parts": [{"name": "Greeting", "does": "Write the greeting.", "files": ["greeting.txt"]}]
            }, "evidence": "Greeting file added."}}}
        ]}]),
    );
    script(&run.root, "inspector", inspector_script);
    run.main
        .ok(
            "start_worker",
            json!({"role": "area_lead", "area": "web", "name": "build-lead"}),
        )
        .await;
    let proposal = eventually(WAIT, async || {
        let task = get(&run.api, &format!("/tasks/{}", run.task)).await;
        task["proposal"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(task)
    })
    .await;
    run.main
        .ok(
            "start_worker",
            json!({"role": "review_lead", "name": "review-lead"}),
        )
        .await;
    (run, proposal)
}

/// The config of a project whose main role runs on omp, with `supervised` under `[main]`, and whose other roles run on `fld dev stub`.
fn main_config(supervised: bool) -> String {
    format!(
        r#"
account = "writer"
deny_commands = ["Bash(psql:*)"]
[main]
supervised = {supervised}
[accounts]
openai-codex = "checker"
[roles.main]
runtime = "omp"
model = "openai-codex/gpt-review-test"
[roles.area_lead]
model = "fold-dev-stub"
[roles.review_lead]
model = "fold-dev-stub"
[roles.reviewer]
model = "fold-dev-stub"
[roles.task_worker]
model = "fold-dev-stub"
"#
    )
}

/// A host and project where fold runs the main agent `main` on omp, with the fake omp's main mode: once the project's interactive main session, which made the area `web` and its task, has ended, fold starts the supervised main, which reads and writes files, plans, asks for a person's decisions from its process tree, starts the area lead `web-lead` (`fld dev stub`, which does nothing) and brings a change of its main workspace onto main.
pub(crate) async fn supervising_main() -> Building {
    supervising_main_with("main", &[]).await
}

/// A host and project where fold starts the supervised main on omp as [`supervising_main`] does, with the fake omp's main `mode`: `main` works as that function says, and `main-handoff` only writes the hand-off note fold asks for. `files` are written into the host folder first, each as `(name, text)`.
async fn supervising_main_with(mode: &str, files: &[(&str, &str)]) -> Building {
    let mut run = project(mode, files, &main_config(true), CHECKS).await;
    script(&run.root, "web-lead", &json!([]));
    run.main.close().await;
    run
}

/// A host and project whose main role runs on omp while the main agent is the user's own session, which `fld claude` starts.
pub(crate) async fn interactive_omp_main() -> Building {
    project("main", &[], &main_config(false), CHECKS).await
}

/// A host with the fake omp in `mode` and `files`, and a project with `config`, `checks` as its fold-checks.toml, the area `web` and one task of it, where nothing runs yet.
pub(crate) async fn project(
    mode: &str,
    files: &[(&str, &str)],
    config: &str,
    checks: &str,
) -> Building {
    let dir = TempDir::new().unwrap();
    let home = dir.path().canonicalize().unwrap();
    for path in ["bin", "app", "run", "config/fold"] {
        fs::create_dir_all(home.join(path)).unwrap();
    }
    fs::write(
        home.join("config/fold/daemon.toml"),
        "listen = '127.0.0.1:0'\n",
    )
    .unwrap();
    fs::write(home.join("worker-mode"), mode).unwrap();
    for (name, text) in files {
        fs::write(home.join(name), text).unwrap();
    }
    for (name, body) in [("omp", OMP), ("claude", CLAUDE)] {
        let path = home.join("bin").join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for program in SHELL_PROGRAMS {
        let found = ["/usr/bin", "/bin"]
            .iter()
            .map(|dir| Path::new(dir).join(program))
            .find(|path| path.exists())
            .unwrap_or_else(|| panic!("no {program} on this host"));
        std::os::unix::fs::symlink(found, home.join("bin").join(program)).unwrap();
    }
    let mut add = fld(&home)
        .args(["account", "add", "writer"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    add.stdin
        .take()
        .unwrap()
        .write_all(b"sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n")
        .unwrap();
    assert!(add.wait().unwrap().success());
    let linked = fld(&home)
        .args([
            "account",
            "link",
            "checker",
            "--provider",
            "openai-codex",
            "--profile",
            "review",
        ])
        .output()
        .unwrap();
    assert!(linked.status.success(), "{linked:?}");
    let socket = home.join("run/fold/fold.sock");
    let daemon = serve(&home).await;
    let root = home.join("app");
    fs::write(root.join("fold-checks.toml"), checks).unwrap();
    let init = fld(&home).current_dir(&root).arg("init").output().unwrap();
    assert!(init.status.success(), "{init:?}");
    fs::write(root.join(".fold/config.toml"), config).unwrap();
    fs::create_dir(root.join(".fold/dev-stub")).unwrap();
    let main = Session::connect_main(&socket, &root, "main").await;
    let api = DaemonClient::new(ClientConfig::running(socket), Some("dev".to_owned()));
    main.ok("create_label", json!({"name": "web", "color": "slate"}))
        .await;
    main.ok("define_area", json!({"name": "web", "label": "web"}))
        .await;
    let task = main.ok("create_task", json!({"title": "Greet fold", "description": "Write Hello, fold! to greeting.txt.", "labels": ["web"]})).await;
    let task = task["id"].as_str().unwrap().to_owned();
    Building {
        _daemon: daemon,
        _dir: dir,
        home,
        root,
        api,
        main,
        task,
    }
}

impl Building {
    /// What the fake omp found for each named try of the boundary mode, once it found them all.
    pub(crate) fn log(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.home.join("worker-log.json")).unwrap())
            .unwrap()
    }

    /// The errors the fake omp wrote; none while it found what it expects.
    pub(crate) fn errors(&self) -> String {
        fs::read_to_string(self.home.join("rpc.errors")).unwrap_or_default()
    }
}

/// fold checks the tools of an omp task worker as it checks a Claude Code worker's: the file tools refuse the project folder with the reason Claude Code's hook gives, another workspace and a path through a link; the shell refuses a folder outside the worker's workspaces and start folder, a command that the role's settings deny and a write to a shared path. A writer that leaves its group and clears its environment ends with its command, or with the stop that interrupts it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_omp_task_workers_tools_refuse_what_the_hook_refuses() {
    let run = building("boundary").await;
    fs::create_dir_all(run.root.join(".fold/ws/t-other")).unwrap();
    let exclude = run.root.join(".fold/exclude");
    let mut rules = fs::read_to_string(&exclude).unwrap_or_default();
    rules.push_str("design/\n");
    fs::write(&exclude, rules).unwrap();
    fs::create_dir_all(run.root.join("design")).unwrap();
    fs::write(run.root.join("design/home.pen"), "home\n").unwrap();
    run.main
        .ok("share_paths", json!({"paths": ["design"]}))
        .await;
    fs::write(run.home.join("shared-ready"), "").unwrap();
    let ws = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        fs::read_to_string(run.home.join("boundary-waiting")).map_err(|_| ())
    })
    .await;
    let log = run.log();
    assert_eq!(
        log["main"],
        "the project folder is fold main and changes only through integration; edit the file in your own workspace under .fold/ws/"
    );
    assert!(
        log["other"]
            .as_str()
            .unwrap()
            .contains("is in another task's workspace"),
        "{log}"
    );
    assert!(
        log["link_write"]
            .as_str()
            .unwrap()
            .contains("symbolic link"),
        "{log}"
    );
    for key in ["bash_main", "bash_other"] {
        let text = log[key].as_str().unwrap();
        assert!(
            text.starts_with(
                "fold runs your shell commands only in your own workspaces or in your start folder "
            ),
            "{key}: {text}"
        );
    }
    assert_eq!(
        log["bash_denied"],
        "the settings of your role deny this command by the rule Bash(psql:*)"
    );
    let shared = log["bash_shared"].as_str().unwrap();
    assert!(
        shared.starts_with(
            "this command writes to design, a shared file of the project folder that your workspace links to; workers only read shared files, and a change there cannot be undone: "
        ),
        "{shared}"
    );
    assert_eq!(log["own"], "exit status 0\nown\n");
    assert_eq!(log["late_written"], false);
    for file in ["main.txt", "linked.txt", "x"] {
        assert!(!run.root.join(file).exists(), "{file}");
    }
    for file in ["x.txt", "x"] {
        assert!(
            !run.root.join(".fold/ws/t-other").join(file).exists(),
            "{file}"
        );
    }
    assert_eq!(
        fs::read_to_string(run.root.join("design/home.pen")).unwrap(),
        "home\n"
    );

    // The stop interrupts the command and ends the writer it left running.
    run.main.ok("stop_worker", json!({"name": "builder"})).await;
    eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        if worker(&view, "builder")["state"] == "stopped" {
            Ok(())
        } else {
            Err(view)
        }
    })
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!Path::new(ws.trim()).join("stopped.txt").exists());

    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}

/// omp runs the worker without its native tools and answers a call to one, such as `eval`, itself, with an error that goes back to the model: the turn goes on and ends well, and fold counts each response as a model call.
#[tokio::test]
async fn omp_answers_an_omp_task_workers_call_to_a_native_tool_and_the_turn_goes_on() {
    let run = building("native").await;
    let outcome = eventually(WAIT, async || {
        fs::read_to_string(run.home.join("eval-outcome")).map_err(|_| ())
    })
    .await;
    assert_eq!(outcome, "answered");
    let cost = eventually(WAIT, async || {
        let cost = get(&run.api, "/cost").await;
        if builder_rows(&cost).is_empty() {
            Err(cost)
        } else {
            Ok(cost)
        }
    })
    .await;
    let rows = builder_rows(&cost);
    assert!(
        rows.iter().all(|row| row["model_calls"] == 2
            && row["call_reports"] == 1
            && row["cost_reports"] == 1
            && row["cost_micro_usd"] == 2000),
        "{cost}"
    );
    let view = get(&run.api, "/workers").await;
    let builder = worker(&view, "builder");
    assert_ne!(builder["state"], "failed", "{view}");
    assert_eq!(builder["failed_turns"], 0, "{view}");
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}

/// fold never answers a host request for a tool it did not register: it ends the turn, and the turn keeps the usage and cost omp reported for the refused response.
#[tokio::test]
async fn a_refused_omp_turn_keeps_the_usage_of_its_responses() {
    let run = building("smuggle").await;
    let outcome = eventually(WAIT, async || {
        fs::read_to_string(run.home.join("eval-outcome")).map_err(|_| ())
    })
    .await;
    assert_eq!(outcome, "abort");
    let cost = eventually(WAIT, async || {
        let cost = get(&run.api, "/cost").await;
        if builder_rows(&cost).is_empty() {
            Err(cost)
        } else {
            Ok(cost)
        }
    })
    .await;
    let rows = builder_rows(&cost);
    assert_eq!(rows.len(), 1, "{cost}");
    let row = &rows[0];
    assert_eq!(row["cost_reports"], 1, "{cost}");
    assert_eq!(row["cost_micro_usd"], 1000, "{cost}");
    assert_eq!(row["token_reports"], 1, "{cost}");
    assert_eq!(row["tokens"]["output"], 1, "{cost}");
    assert_eq!(row["model_calls"], 1, "{cost}");
    let errors = run.errors();
    assert!(errors.is_empty(), "{errors}");
}

/// The cost measurements of the omp task worker `builder`.
fn builder_rows(cost: &Value) -> Vec<Value> {
    cost["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["worker"] == "builder")
        .cloned()
        .collect()
}

/// A person continues a stopped omp task worker with its role's current settings. An omp launch checks what its seat needs, and a task worker needs no review pin.
#[tokio::test]
async fn a_person_continues_an_omp_task_worker_with_its_role_settings() {
    let run = building("build").await;
    eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        fs::read_to_string(run.home.join("worker-v1")).map_err(|_| ())
    })
    .await;
    run.main.ok("stop_worker", json!({"name": "builder"})).await;
    let view = eventually(WAIT, async || {
        let view = get(&run.api, "/workers").await;
        if worker(&view, "builder")["state"] == "stopped" {
            Ok(view)
        } else {
            Err(view)
        }
    })
    .await;
    assert!(
        worker(&view, "builder")["route"].get("effort").is_none(),
        "a model that lists no thinking level runs at omp's own default"
    );
    assert!(!run.home.join("thinking-levels").exists());
    let session = worker(&view, "builder")["session_id"].clone();
    let response = run
        .api
        .request(
            Method::POST,
            "/api/v1/projects/app/workers/builder/apply-settings",
            Some(&json!({
                "expected_session": session, "expected_runtime": "omp",
                "expected_model": MODEL, "expected_account": "checker",
            })),
        )
        .await
        .unwrap();
    assert!(response.is_success(), "{response:?}");
}

/// An omp task worker whose role sets no effort runs at fold's default effort, medium, when its model lists that level, and its route records that effort, so the cost and the route show what ran.
#[tokio::test]
async fn an_omp_task_worker_without_an_effort_runs_and_records_medium_when_its_model_lists_it() {
    let run = building_with("build", &[("omp-thinking", "low medium high")]).await;
    let view = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        fs::read_to_string(run.home.join("worker-v1")).map_err(|_| ())?;
        Ok::<_, ()>(get(&run.api, "/workers").await)
    })
    .await;
    assert_eq!(worker(&view, "builder")["route"]["effort"], "medium");
    let levels = fs::read_to_string(run.home.join("thinking-levels")).unwrap();
    assert!(
        !levels.is_empty() && levels.lines().all(|level| level == "medium"),
        "{levels}"
    );
}

/// A message that comes while the omp task worker's turn runs keeps that turn going once, as Claude Code's Stop hook does: omp gets one more prompt, and fold counts one turn.
#[tokio::test]
async fn a_message_during_an_omp_task_workers_turn_keeps_the_turn_going_once() {
    let run = building("unread").await;
    eventually(WAIT, async || {
        fs::read_to_string(run.home.join("unread-waiting")).map_err(|_| ())
    })
    .await;
    run.main
        .ok(
            "send_message",
            json!({"to": ["builder"], "body": "Use blue."}),
        )
        .await;
    fs::write(run.home.join("unread-go"), "").unwrap();
    // A turn of fold's ends with at most one more prompt of omp's, for the messages the fake never acknowledges.
    let prompts = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let prompts = fs::read_to_string(run.home.join("prompts")).unwrap_or_default();
        let view = get(&run.api, "/workers").await;
        let builder = worker(&view, "builder");
        let turns = builder["turns"].as_u64().unwrap();
        let count = prompts.lines().count() as u64;
        if builder["state"] != "working" && turns >= 1 && count > turns && count <= 2 * turns {
            Ok(prompts)
        } else {
            Err((count, turns, builder["state"].clone()))
        }
    })
    .await;
    let second: Value = serde_json::from_str(prompts.lines().nth(1).unwrap()).unwrap();
    let first: Value = serde_json::from_str(prompts.lines().next().unwrap()).unwrap();
    assert_eq!(second["process"], first["process"]);
    assert!(
        second["message"]
            .as_str()
            .unwrap()
            .contains("unread fold messages"),
        "{second}"
    );
}

/// A new session that fold started for a full context, and whose first turn began past the hand-off point, as every process of the fake omp's `refull` mode does, stops for a person: another new session would begin the same way. fold starts exactly one new session.
#[tokio::test]
async fn an_omp_task_workers_new_session_that_begins_full_stops_for_a_person() {
    let run = building_with("refull", &[("omp-window", "1000"), ("omp-scale", "450")]).await;
    let builder = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let view = get(&run.api, "/workers").await;
        let builder = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "builder")
            .filter(|row| {
                row["last_error"]
                    .as_str()
                    .is_some_and(|error| error.contains("began past its hand-off point"))
            })
            .cloned();
        builder.ok_or(view)
    })
    .await;
    let items = get(&run.api, "/needs-you").await;
    let item = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "context_exhausted")
        .unwrap_or_else(|| panic!("{items}"));
    assert_eq!(item["agents"], json!(["builder"]));
    let prompts = fs::read_to_string(run.home.join("prompts")).unwrap();
    let sessions: std::collections::BTreeSet<String> = prompts
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["session"].to_string())
        .collect();
    assert_eq!(sessions.len(), 2, "{prompts}");
    assert!(
        sessions.contains(&builder["session_id"].to_string()),
        "{builder}"
    );
}

/// omp compacts nothing, so an omp task worker whose context reaches its hand-off point, in the window that omp's catalog lists for its model, goes on in a new session that fold starts with its assignment, as does one whose request no longer fits the model; neither waits for a person.
#[tokio::test]
async fn an_omp_task_worker_whose_context_fills_goes_on_in_a_new_session() {
    for (mode, files) in [
        ("full", &[("omp-window", "1000"), ("omp-scale", "450")][..]),
        ("overflow", &[("overflow", "")][..]),
    ] {
        let run = building_with(mode, files).await;
        let prompts = eventually(WAIT, async || {
            let errors = run.errors();
            assert!(errors.is_empty(), "{mode}: {errors}");
            let prompts: Vec<Value> = fs::read_to_string(run.home.join("prompts"))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            if prompts.len() >= 2 {
                Ok(prompts)
            } else {
                Err(prompts)
            }
        })
        .await;
        let (first, second) = (&prompts[0], &prompts[1]);
        assert_ne!(first["session"], second["session"], "{mode}: {prompts:?}");
        assert_eq!(second["resumed"], false, "{mode}");
        assert!(
            second["message"]
                .as_str()
                .unwrap()
                .contains("reached the size at which fold hands it off"),
            "{mode}: {second}"
        );
        let view = get(&run.api, "/workers").await;
        let builder = worker(&view, "builder");
        assert_eq!(builder["session_id"], second["session"], "{mode}");
        assert_ne!(builder["state"], "failed", "{mode}: {builder}");
    }
}

/// omp compacts nothing, so an omp area lead whose context reaches its hand-off point, in the window that omp's catalog lists for its model, is asked for a note as a Claude Code lead is, and goes on in a new session whose first turn holds the note.
#[tokio::test]
async fn an_omp_area_lead_hands_off_into_a_new_session_with_its_note() {
    let files = [("omp-window", "1000"), ("omp-scale", "450")];
    hands_off(leading("lead-handoff", &files).await, "web-lead").await;
}

/// The omp review lead hands off as an omp area lead does.
#[tokio::test]
async fn the_omp_review_lead_hands_off_into_a_new_session_with_its_note() {
    let files = [("omp-window", "1000"), ("omp-scale", "450")];
    hands_off(reviewing_lead("lead-handoff", &files).await, "review-lead").await;
}

/// The supervised main on omp hands off as an omp lead does: fold asks for its note at the hand-off point and starts it in a new session whose first turn holds the note.
#[tokio::test]
async fn the_supervised_omp_main_hands_off_into_a_new_session_with_its_note() {
    let files = [("omp-window", "1000"), ("omp-scale", "450")];
    hands_off(supervising_main_with("main-handoff", &files).await, "main").await;
}

/// The omp lead or supervised main `name` of `run` hands off at its hand-off point into a new session whose first turn holds its note.
async fn hands_off(run: Building, name: &str) {
    let prompts = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let prompts: Vec<Value> = fs::read_to_string(run.home.join("prompts"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let fresh = prompts
            .iter()
            .any(|turn| turn["session"] != prompts[0]["session"]);
        if fresh { Ok(prompts) } else { Err(prompts) }
    })
    .await;
    let first = &prompts[0];
    let asked = prompts
        .iter()
        .position(|turn| {
            turn["message"]
                .as_str()
                .is_some_and(|text| text.contains("Call write_handoff now"))
        })
        .unwrap_or_else(|| panic!("{prompts:?}"));
    assert_eq!(prompts[asked]["session"], first["session"], "{prompts:?}");
    let fresh = prompts
        .iter()
        .find(|turn| turn["session"] != first["session"])
        .unwrap();
    assert_eq!(fresh["resumed"], false);
    let message = fresh["message"].as_str().unwrap();
    assert!(
        message.contains(
            "Your hand-off note from your last session:\nLead note: the greeting task waits for its worker."
        ),
        "{message}"
    );
    let view = get(&run.api, "/workers").await;
    let lead = worker(&view, name);
    assert_eq!(lead["session_id"], fresh["session"], "{lead}");
    assert_eq!(lead["route"]["runtime"], "omp");
    assert_ne!(lead["state"], "failed", "{lead}");
}

/// An omp area lead whose request no longer fits the model has no room left for a note, so it goes on in a new session that fold starts with the fold summary alone; it waits for no person.
#[tokio::test]
async fn an_omp_area_lead_whose_context_overflows_goes_on_in_a_new_session() {
    overflows(
        leading("lead-overflow", &[("overflow", "")]).await,
        "web-lead",
    )
    .await;
}

/// The omp review lead goes on in a new session when its request no longer fits the model, as an omp area lead does.
#[tokio::test]
async fn the_omp_review_leads_context_overflows_into_a_new_session() {
    overflows(
        reviewing_lead("lead-overflow", &[("overflow", "")]).await,
        "review-lead",
    )
    .await;
}

/// The omp lead `name` of `run`, whose first request no longer fits the model, goes on in a new session with the fold summary alone.
async fn overflows(run: Building, name: &str) {
    let prompts = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let prompts: Vec<Value> = fs::read_to_string(run.home.join("prompts"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        if prompts.len() >= 2 {
            Ok(prompts)
        } else {
            Err(prompts)
        }
    })
    .await;
    let (first, second) = (&prompts[0], &prompts[1]);
    assert_ne!(first["session"], second["session"], "{prompts:?}");
    assert_eq!(second["resumed"], false);
    let message = second["message"].as_str().unwrap();
    assert!(
        message.contains("Your last session wrote no hand-off note."),
        "{message}"
    );
    let view = get(&run.api, "/workers").await;
    let lead = worker(&view, name);
    assert_eq!(lead["session_id"], second["session"], "{lead}");
    assert_ne!(lead["state"], "failed", "{lead}");
}

/// An omp area lead whose new session, which fold started at the hand-off point, began past that point already, as every process of the fake omp's `lead-refull` mode does, stops for a person: another new session would begin the same way. fold starts exactly one new session.
#[tokio::test]
async fn an_omp_area_leads_new_session_that_begins_full_stops_for_a_person() {
    let run = leading(
        "lead-refull",
        &[("omp-window", "1000"), ("omp-scale", "450")],
    )
    .await;
    let lead = eventually(WAIT, async || {
        let errors = run.errors();
        assert!(errors.is_empty(), "{errors}");
        let view = get(&run.api, "/workers").await;
        let lead = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "web-lead")
            .filter(|row| {
                row["last_error"]
                    .as_str()
                    .is_some_and(|error| error.contains("began past its hand-off point"))
            })
            .cloned();
        lead.ok_or(view)
    })
    .await;
    let items = get(&run.api, "/needs-you").await;
    let item = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "context_exhausted")
        .unwrap_or_else(|| panic!("{items}"));
    assert_eq!(item["agents"], json!(["web-lead"]));
    let prompts = fs::read_to_string(run.home.join("prompts")).unwrap();
    let sessions: std::collections::BTreeSet<String> = prompts
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["session"].to_string())
        .collect();
    assert_eq!(sessions.len(), 2, "{prompts}");
    assert!(sessions.contains(&lead["session_id"].to_string()), "{lead}");
    assert!(
        prompts.contains("Your hand-off note from your last session:"),
        "{prompts}"
    );
}
