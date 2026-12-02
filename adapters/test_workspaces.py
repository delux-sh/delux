"""Focused workspace persistence, security, and real isolated-tmux recovery tests.

Run: python3 -m unittest discover -s adapters -p test_workspaces.py
"""
import copy
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location('workspaces', Path(__file__).with_name('workspaces.py'))
worker = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(worker)


def sample(directory):
    session = {'id': '$1', 'server_pid': 1234, 'server_start': 10, 'created': 11,
               'socket_path': str(directory / 'tmux.sock')}
    return {'id': worker.runtime_id(session), 'name': 'remembered', 'session': session, 'updated': 12,
            'windows': [{'name': 'editor', 'layout': '0000,80x24,0,0{39x24,0,0,1,40x24,40,0,2}',
                         'active': True, 'panes': [
                             {'id': '%1', 'directory': str(directory), 'active': True, 'omp': None},
                             {'id': '%2', 'directory': str(directory), 'active': False, 'omp': None}]}]}


class WorkspaceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name).resolve()
        self.environment = patch.dict(os.environ, {'HOME': str(self.home), 'XDG_STATE_HOME': str(self.home / 'state'),
                                                   'PI_CONFIG_DIR': '.omp', 'PI_CODING_AGENT_DIR': '', 'PI_PROFILE': ''})
        self.environment.start()
        self.addCleanup(self.environment.stop)
        self.record = sample(self.home)

    def enable(self):
        with worker.Store() as store:
            worker.atomic(store.root, 'enabled', b'1\n')

    def session_file(self, session_id='conversation-123'):
        path = self.home / 'conversation.jsonl'
        path.write_text(json.dumps({'type': 'title', 'v': 1, 'title': ''}) + '\n' +
                        json.dumps({'type': 'session', 'id': session_id, 'cwd': str(self.home)}) + '\n')
        return {'session_id': session_id, 'session_file': str(path), 'profile': 'work', 'cwd': str(self.home)}

    def test_disabled_recorder_never_creates_storage(self):
        self.assertFalse(worker.execute({'action': 'record'})['recorded'])
        self.assertFalse((self.home / 'state').exists())

    def test_layout_round_trip_and_invalid_structure(self):
        layout = self.record['windows'][0]['layout']
        self.assertEqual(worker.layout(layout, ['%1', '%2']), (80, 24))
        remapped = worker.remap_layout(layout, {'%1': '%8', '%2': '%19'})
        self.assertEqual(worker.layout(remapped, ['%8', '%19']), (80, 24))
        for value in [layout + ';run-shell evil', layout.replace(',2}', ',1}'), '0000,80x24,0,0{}']:
            with self.subTest(value=value), self.assertRaises(worker.WorkspaceError):
                worker.layout(value, ['%1', '%2'])

    def test_malformed_metadata_and_filename_injection(self):
        for key in ['../escape', '/absolute', 'g' * 64, 'a' * 63]:
            value = dict(self.record, id=key)
            with self.subTest(key=key), self.assertRaises(worker.WorkspaceError):
                worker.validate_record(value)
            with self.assertRaises(worker.WorkspaceError):
                worker.execute({'action': 'forget', 'id': key})
        with worker.Store() as store:
            worker.atomic(store.records, 'unexpected.json', b'{}')
            with self.assertRaises(worker.WorkspaceError):
                store.load()
        for control in ('\x1b', '\x7f', '\x85', '\x9f'):
            value = copy.deepcopy(self.record)
            value['windows'][0]['panes'][0]['directory'] += control
            with self.subTest(control=control), self.assertRaises(worker.WorkspaceError):
                worker.validate_record(value)

    def test_private_atomic_files_and_lock_exclusion(self):
        with worker.Store() as store:
            store.save(self.record)
            self.assertEqual(store.load()[self.record['id']], self.record)
            path = Path(worker.root_path())
            self.assertEqual(path.stat().st_mode & 0o777, 0o700)
            self.assertEqual((path / 'records' / (self.record['id'] + '.json')).stat().st_mode & 0o777, 0o600)
            with self.assertRaisesRegex(worker.WorkspaceError, 'Another workspace operation'):
                with worker.Store():
                    self.fail('Lock acquisition should fail, not enter.')
        with worker.Store() as store:
            self.assertEqual(len(store.load()), 1)

    def test_symlinks_and_hardlinks_rejected(self):
        outside = self.home / 'outside'
        outside.write_text('untouched')
        with worker.Store() as store:
            name = self.record['id'] + '.json'
            os.symlink(outside, name, dir_fd=store.records)
            with self.assertRaises(OSError):
                store.save(self.record)
            os.unlink(name, dir_fd=store.records)
            os.link(outside, name, dst_dir_fd=store.records)
            with self.assertRaises(worker.WorkspaceError):
                store.save(self.record)
        self.assertEqual(outside.read_text(), 'untouched')

    def test_persisted_header_must_match_exact_identity(self):
        value = self.session_file()
        path = Path(value['session_file'])
        header = path.read_text().splitlines()[-1] + '\n'
        for prefix in ('', json.dumps({'type': 'title', 'v': 1, 'title': 'Remember me'}) + '\n'):
            with self.subTest(title_slot=bool(prefix)):
                path.write_text(prefix + header)
                worker.verify_session(value)
                with self.assertRaisesRegex(worker.WorkspaceError, 'identity changed'):
                    worker.verify_session(dict(value, session_id='another-conversation'))
        with self.assertRaises(FileNotFoundError):
            worker.verify_session(dict(value, session_file=str(self.home / 'allocated-but-not-persisted.jsonl')))
        moved = self.home / 'moved.jsonl'
        Path(value['session_file']).rename(moved)
        worker.verify_session(dict(value, session_file=str(moved)))

    def test_session_header_requires_one_bounded_optional_title(self):
        value = self.session_file()
        path = Path(value['session_file'])
        title, header = path.read_text().splitlines(keepends=True)
        for contents in (title, title + title + header, '{}\n' + header,
                         title + header.rstrip('\n'), title + '{}' * 32769 + '\n',
                         '{"type":"title","title":"' + 'x' * 65536 + '"}\n' + header):
            with self.subTest(prefix=contents[:80]):
                path.write_text(contents)
                with self.assertRaises((worker.WorkspaceError, ValueError)):
                    worker.verify_session(value)

    def test_unrecorded_resume_arguments_block_duplicate_conversations(self):
        value = self.session_file()
        path = self.home / ('long path ' + 'x' * 140 + '.jsonl')
        Path(value['session_file']).rename(path)
        value['session_file'] = str(path)
        for arguments in [('--resume', str(path)), ('--resume=' + str(path),),
                          ('--restore', value['session_id']), ('-r', str(path))]:
            with self.subTest(arguments=arguments):
                child = subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.read()', *arguments],
                                         stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                try:
                    with self.assertRaisesRegex(worker.WorkspaceError, 'refusing duplicate'):
                        worker.assert_conversations_idle([value])
                finally:
                    child.terminate()
                    child.wait(timeout=3)
                    child.stdin.close()

    def test_install_explicit_profile_and_owned_marker(self):
        extension = worker.MARKER + '\nconst source = "__DELUX_WORKSPACES_PYTHON__";\n'
        result = worker.install_extension('work', extension, 'print("record")')
        path = self.home / '.omp/profiles/work/agent/extensions/delux-workspaces.ts'
        self.assertTrue(path.exists())
        self.assertIn('Restart/resume', result)
        self.assertIn('print(\\"record\\")', path.read_text())
        self.assertNotIn('__DELUX_WORKSPACES_PYTHON__', path.read_text())
        self.assertFalse(path.with_name('delux-agent-status.ts').exists())
        path.write_text('// user extension\n')
        with self.assertRaisesRegex(worker.WorkspaceError, 'unowned'):
            worker.install_extension('work', extension, 'replacement')
        for selected in ['../../escape', 'Work', 'bad;command', 'nul']:
            with self.assertRaises(worker.WorkspaceError):
                worker.install_extension(selected, extension, 'replacement')

    def test_inventory_error_is_not_missing(self):
        tmux = worker.Tmux()
        with patch.object(worker, 'run', return_value=(1, 'error connecting to /tmp/socket (Permission denied)\n')):
            with self.assertRaises(worker.WorkspaceError):
                tmux.sessions()
        with patch.object(worker, 'run', return_value=(1, 'error connecting to /tmp/socket (No such file or directory)\n')):
            self.assertEqual(tmux.sessions(), [])
        with patch.object(worker, 'run', return_value=(1, 'no server running on /tmp/socket\nextra output\n')):
            with self.assertRaises(worker.WorkspaceError):
                tmux.sessions()

    def test_malformed_sidecar_cannot_be_imported(self):
        with worker.Store() as store:
            worker.atomic(store.omp, 'a' * 64 + '.json', b'{"version":1}')
            with self.assertRaises(worker.WorkspaceError):
                store.sidecars()

    def test_profile_override_matches_reporting_installer(self):
        extension = worker.MARKER + '\nconst source = "__DELUX_WORKSPACES_PYTHON__";\n'
        inherited = self.home / '.omp/profiles/work/agent'
        with patch.dict(os.environ, {'PI_PROFILE': 'work', 'PI_CODING_AGENT_DIR': str(inherited)}):
            worker.install_extension('default', extension, 'source')
        self.assertTrue((self.home / '.omp/agent/extensions/delux-workspaces.ts').exists())
        self.assertFalse(inherited.exists())


@unittest.skipUnless(shutil.which('tmux'), 'isolated tmux integration requires tmux 3.2+')
class TmuxWorkspaceTests(WorkspaceTests):
    def setUp(self):
        super().setUp()
        self.socket = str(self.home / 'tmux.sock')
        self.tmux = worker.Tmux(self.socket)
        self.factory = patch.object(worker, 'Tmux', side_effect=lambda socket=None: self.tmux)
        self.factory.start()
        self.addCleanup(self.factory.stop)
        self.addCleanup(lambda: subprocess.run(['tmux', '-S', self.socket, 'kill-server'], stdout=subprocess.DEVNULL,
                                               stderr=subprocess.DEVNULL, timeout=3))
        self.tmux.call('new-session', '-d', '-s', 'external', '-x', '100', '-y', '32', '-c', str(self.home), '--', '/bin/sh')
        self.session = self.tmux.sessions()[0]
        self.pane = self.tmux.field(self.session['id'] + ':', 'pane_id')
        self.tmux.call('split-window', '-d', '-h', '-t', self.pane, '-c', str(self.home), '--', '/bin/sh')
        self.tmux.call('new-window', '-d', '-t', self.session['id'] + ':', '-n', 'second', '-c', str(self.home), '--', '/bin/sh')

    def event(self, value, process_pid=None):
        if process_pid is None:
            process_pid = int(self.tmux.field(self.pane, 'pane_pid'))
        return worker.execute({'action': 'record', 'pane_id': self.pane, 'process_pid': process_pid,
                               'tmux': self.socket + ',' + str(self.session['server_pid']) + ',0', 'omp': value})

    def scan(self):
        return worker.execute({'action': 'scan'})['snapshot']

    def test_capture_external_sessions_disable_and_forget(self):
        snapshot = self.scan()
        self.assertTrue(snapshot['recording'])
        self.assertEqual(len(snapshot['records']), 1)
        record = snapshot['records'][0]
        self.assertEqual([len(w['panes']) for w in record['windows']], [2, 1])
        reply = worker.execute({'action': 'disable'})
        self.assertFalse(reply['snapshot']['recording'])
        self.assertFalse(self.event(None)['recorded'])
        worker.execute({'action': 'forget', 'id': record['id']})
        self.assertEqual(self.scan()['records'], [])
        self.assertEqual(self.tmux.sessions(), [self.session])

    def test_stop_and_restore_full_multiwindow_layout_without_command_replay(self):
        original = self.scan()['records'][0]
        stopped = worker.execute({'action': 'stop', 'record': original})
        self.assertEqual(stopped['snapshot']['live'], [])
        saved = stopped['snapshot']['records'][0]
        with patch.dict(os.environ, {'LC_ALL': 'POSIX'}):
            restored = worker.execute({'action': 'restart', 'record': saved})
        self.assertEqual(self.tmux.call('show-environment', '-g', 'LC_ALL'), 'LC_ALL=POSIX')
        current = restored['snapshot']['records'][0]
        self.assertEqual(current['id'], original['id'])
        self.assertNotEqual(current['session'], original['session'])
        self.assertEqual([w['name'] for w in current['windows']], [w['name'] for w in original['windows']])
        self.assertEqual([w['active'] for w in current['windows']], [w['active'] for w in original['windows']])
        for old, new in zip(original['windows'], current['windows']):
            mapping = dict(zip([p['id'] for p in old['panes']], [p['id'] for p in new['panes']]))
            self.assertEqual(worker.remap_layout(old['layout'], mapping), new['layout'])
            self.assertEqual([p['active'] for p in old['panes']], [p['active'] for p in new['panes']])
        with self.assertRaises(worker.WorkspaceError):
            worker.execute({'action': 'restart', 'record': current})

    def test_three_pane_restore_preserves_directory_positions(self):
        self.tmux.call('split-window', '-d', '-h', '-t', self.pane, '-c', str(self.home), '--', '/bin/sh')
        window = self.tmux.field(self.pane, 'window_id')
        panes = self.tmux.call('list-panes', '-t', window, '-F', '#{pane_id}').splitlines()
        for name, pane in zip(('a', 'b', 'c'), panes):
            directory = self.home / name
            directory.mkdir()
            # respawn-pane can return before its child has entered the requested cwd.
            # Signal from the new shell before sampling the baseline directory.
            channel = 'directory-ready-' + name
            self.tmux.call('respawn-pane', '-k', '-t', pane, '-c', str(directory), '--',
                           '/bin/sh', '-c', 'tmux -S "$1" wait-for -S "$2"; exec /bin/sh',
                           'directory-fixture', self.socket, channel)
            self.tmux.call('wait-for', channel)

        def positions(target):
            return self.tmux.call('list-panes', '-t', target, '-F',
                                  '#{pane_left},#{pane_top},#{pane_width},#{pane_height} #{pane_current_path}')

        before = positions(window)
        record = self.scan()['records'][0]
        saved = worker.execute({'action': 'stop', 'record': record})['snapshot']['records'][0]
        restored = worker.execute({'action': 'restart', 'record': saved})
        first_pane = restored['snapshot']['records'][0]['windows'][0]['panes'][0]['id']
        self.assertEqual(positions(self.tmux.field(first_pane, 'window_id')), before)
        sid = restored['restored']['id']
        # A real attached client must resize the recovered windows, rather than
        # merely reporting that a window option was unset.
        client = subprocess.run(['tmux', '-S', self.socket, '-C', 'attach-session', '-t', sid],
                                input='refresh-client -C 72,20\nlist-panes -t ' + sid + ' -F "width=#{window_width}"\ndetach-client\n',
                                text=True, capture_output=True, timeout=3)
        self.assertEqual(client.returncode, 0, client.stderr)
        self.assertIn('width=72', client.stdout.splitlines())

    def test_dead_sidecars_are_pruned_without_losing_saved_conversations(self):
        self.enable()
        value = self.session_file()
        self.event(value)
        record = self.scan()['records'][0]
        worker.execute({'action': 'stop', 'record': record})
        snapshot = self.scan()
        self.assertEqual(snapshot['records'][0]['windows'][0]['panes'][0]['omp'], value)
        with worker.Store() as store:
            self.assertEqual(store.sidecars(), [])

    def test_failed_omp_launch_keeps_its_pane_and_exact_conversation(self):
        self.enable()
        value = self.session_file()
        project = self.home / 'project'
        project.mkdir()
        value['cwd'] = str(project)
        self.event(value)
        record = self.scan()['records'][0]
        saved = worker.execute({'action': 'stop', 'record': record})['snapshot']['records'][0]
        binary = self.home / 'bin'
        binary.mkdir()
        executable = binary / 'omp'
        executable.write_text('#!/bin/sh\necho "fixture authentication failure" >&2\nexit 42\n')
        executable.chmod(0o700)
        with patch.dict(os.environ, {'PATH': str(binary) + os.pathsep + os.environ['PATH']}):
            restored = worker.execute({'action': 'restart', 'record': saved})
        record = restored['snapshot']['records'][0]
        pane = next(p for w in record['windows'] for p in w['panes'] if p['omp'])
        self.assertEqual(pane['directory'], value['cwd'])
        self.assertEqual(self.tmux.field(pane['id'], 'pane_dead'), '1')
        self.assertEqual(self.tmux.field(pane['id'], 'pane_dead_status'), '42')
        # tmux's exit banner can push the last output into the pane's scrollback.
        self.assertIn('fixture authentication failure', self.tmux.call('capture-pane', '-p', '-S', '-', '-t', pane['id']))
        refreshed = self.scan()['records'][0]
        self.assertIn(value, [p['omp'] for w in refreshed['windows'] for p in w['panes']])

    def test_null_missing_and_mismatched_identity_clear_previous_sidecar(self):
        self.enable()
        value = self.session_file()
        self.assertTrue(self.event(value)['recorded'])
        self.assertTrue(any(p['omp'] for w in self.scan()['records'][0]['windows'] for p in w['panes']))
        for replacement in [None, dict(value, session_file=str(self.home / 'not-yet-written.jsonl')),
                            dict(value, session_id='wrong-header-id')]:
            self.event(value)
            self.event(replacement)
            record = self.scan()['records'][0]
            self.assertFalse(any(p['omp'] for w in record['windows'] for p in w['panes']))
            with worker.Store() as store:
                self.assertEqual(store.sidecars(), [])

    def test_live_conversation_refuses_duplicate_restart(self):
        self.enable()
        value = self.session_file()
        self.event(value)
        saved = self.scan()['records'][0]
        other = copy.deepcopy(saved)
        other['session']['id'] = '$999'
        other['id'] = worker.runtime_id(other['session'])
        other['name'] = 'other'
        with worker.Store() as store:
            store.save(other)
        with self.assertRaisesRegex(worker.WorkspaceError, 'OMP conversation'):
            worker.execute({'action': 'restart', 'record': other})

    def test_reused_tmux_id_guard_never_kills_new_lifetime(self):
        record = self.scan()['records'][0]
        stale = copy.deepcopy(record)
        stale['session']['server_start'] += 1
        with self.assertRaises(worker.WorkspaceError):
            worker.execute({'action': 'stop', 'record': stale})
        with self.assertRaises(worker.WorkspaceError):
            self.tmux.guarded(stale['session'], ['kill-session', '-t', stale['session']['id']])
        self.assertEqual(self.tmux.sessions(), [self.session])

    def test_capture_failure_preserves_previous_complete_record(self):
        original = self.scan()['records'][0]
        with patch.object(self.tmux, 'capture', side_effect=worker.WorkspaceError('window changed')):
            with self.assertRaises(worker.WorkspaceError):
                self.scan()
            with self.assertRaises(worker.WorkspaceError):
                worker.execute({'action': 'stop', 'record': original})
        with worker.Store() as store:
            self.assertEqual(store.load()[original['id']], original)
        self.assertEqual(self.tmux.sessions(), [self.session])

    def test_exact_omp_resume_preserves_profile_cwd_and_file(self):
        self.enable()
        value = self.session_file()
        self.event(value)
        original = self.scan()['records'][0]
        stopped = worker.execute({'action': 'stop', 'record': original})['snapshot']['records'][0]
        binary = self.home / 'bin'
        binary.mkdir()
        executable = binary / 'omp'
        receipt = self.home / 'resume.json'
        executable.write_text('#!/usr/bin/env python3\nimport json, os, sys, time\n'
                              + 'open(' + repr(str(receipt)) + ', "w").write(json.dumps({"argv":sys.argv[1:],"cwd":os.getcwd()}))\n'
                              + 'time.sleep(60)\n')
        executable.chmod(0o700)
        # A transport/helper process references the same identity as data, not
        # as a resume invocation. It must not prevent the actual OMP restart.
        request = json.dumps({'action': 'restart', 'record': stopped, 'example_option': '--resume'})
        transport = subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.read()', request],
                                     stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            with patch.dict(os.environ, {'PATH': str(binary) + os.pathsep + os.environ['PATH']}):
                reply = worker.execute({'action': 'restart', 'record': stopped})
        finally:
            transport.terminate()
            transport.wait(timeout=3)
            transport.stdin.close()
        # Wait boundedly for the new interpreter to publish its receipt.
        script = 'for i in 1 2 3 4 5 6 7 8 9 10; do test -f "$1" && exit 0; sleep .05; done; exit 1'
        subprocess.run(['/bin/sh', '-c', script, 'wait-receipt', str(receipt)], check=True, timeout=2)
        captured = json.loads(receipt.read_text())
        self.assertEqual(captured['argv'], ['--profile', 'work', '--resume', value['session_file']])
        self.assertEqual(captured['cwd'], value['cwd'])
        self.assertNotIn('--restore', captured['argv'])
        self.assertEqual(reply['restored'], reply['snapshot']['records'][0]['session'])

    def test_surviving_omp_process_blocks_resume_after_tmux_disappears(self):
        self.enable()
        self.event(self.session_file(), process_pid=os.getpid())
        original = self.scan()['records'][0]
        saved = worker.execute({'action': 'stop', 'record': original})['snapshot']['records'][0]
        self.assertEqual(self.tmux.sessions(), [])
        with self.assertRaisesRegex(worker.WorkspaceError, 'recorded OMP process is still alive'):
            worker.execute({'action': 'restart', 'record': saved})

    def test_metadata_metacharacters_never_execute_commands(self):
        original = self.scan()['records'][0]
        saved = worker.execute({'action': 'stop', 'record': original})['snapshot']['records'][0]
        marker = self.home / 'injected'
        cwd = self.home / '#(touch injected)'
        cwd.mkdir()
        saved['name'] = 'literal#(touch ' + str(marker) + ')'
        saved['windows'][0]['name'] = "literal'; run-shell 'touch " + str(marker) + "';"
        for window in saved['windows']:
            for pane in window['panes']:
                pane['directory'] = str(cwd)
        with worker.Store() as store:
            store.save(saved)
        reply = worker.execute({'action': 'restart', 'record': saved})
        restored = reply['snapshot']['records'][0]
        self.assertEqual(restored['name'], saved['name'])
        self.assertEqual(restored['windows'][0]['name'], saved['windows'][0]['name'])
        self.assertEqual(restored['windows'][0]['panes'][0]['directory'], str(cwd))
        self.assertFalse(marker.exists())

    def test_interrupted_restore_intent_blocks_replay(self):
        original = self.scan()['records'][0]
        saved = worker.execute({'action': 'stop', 'record': original})['snapshot']['records'][0]
        original_call = self.tmux.call

        def fail_creation(*args, **kwargs):
            if args[0] == 'new-session':
                raise worker.WorkspaceError('transport lost')
            return original_call(*args, **kwargs)

        with patch.object(self.tmux, 'call', side_effect=fail_creation):
            with self.assertRaisesRegex(worker.WorkspaceError, 'transport lost'):
                worker.execute({'action': 'restart', 'record': saved})
        with self.assertRaisesRegex(worker.WorkspaceError, 'previous restart outcome'):
            worker.execute({'action': 'restart', 'record': saved})
        self.assertEqual(self.tmux.sessions(), [])
        worker.execute({'action': 'forget', 'id': saved['id']})
        self.assertEqual(self.scan()['records'], [])
        with worker.Store() as store:
            self.assertIsNone(worker.read_file(store.root, 'restart-' + saved['id']))


if __name__ == '__main__':
    unittest.main()
