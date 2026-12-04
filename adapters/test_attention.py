import copy
import json
import os
import socket
import stat
import tempfile
import threading
import time
import unittest
import uuid
from unittest import mock

import attention


class Endpoint:
    """An actual private Unix endpoint; never contacts a user's tmux or OMP."""
    def __init__(self, root):
        self.root = root
        self.instance = str(uuid.uuid4())
        self.token = 'ab' * 32
        self.tmux = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.tmux.bind(os.path.join(root, 'default'))
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.path = os.path.join(root, self.instance + '.sock')
        self.socket.bind(self.path)
        os.chmod(self.path, 0o600)
        self.socket.listen()
        self.socket.settimeout(0.05)
        self.metadata = dict(version=1, instanceID=self.instance, pid=200, token=self.token,
                             endpoint=self.instance + '.sock', paneID='%1', tmuxSocket=os.path.join(root, 'default'),
                             serverPID=100, serverStarted=12345, panePID=150)
        self.file = os.path.join(root, self.instance + '.json')
        self.save()
        self.pane = dict(paneID='%1', sessionID='$2', serverPID=100, serverStarted=12345,
                         sessionCreated=12346, tmuxSocket=self.metadata['tmuxSocket'], panePID=150)
        self.record = dict(id='question-1', revision='revision-1', kind='question', title='Choose', context='Actual question',
                           options=[dict(id='first', label='First')], updatedAt=12347, canRespond=True)
        self.records = [self.record]
        self.session = 'harness-session'
        self.activity = 'idle'
        self.snapshot_fields = {}
        self.mode = 'normal'
        self.requests = []
        self.delivered = 0
        self.ledger = {}
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    def save(self):
        with open(self.file, 'w') as stream:
            json.dump(self.metadata, stream)
        os.chmod(self.file, 0o600)

    def serve(self):
        while not self.stop.is_set():
            try:
                client, _ = self.socket.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with client:
                client.settimeout(1)
                data = bytearray()
                try:
                    while b'\n' not in data and len(data) <= attention.MAX_BYTES:
                        chunk = client.recv(65536)
                        if not chunk:
                            break
                        data.extend(chunk)
                    request = json.loads(data)
                    self.requests.append(request)
                    if request.get('token') != self.token:
                        continue
                    if request['op'] == 'snapshot':
                        response = dict(version=1, instanceID=self.instance, harnessSessionID=self.session,
                                        paneID='%1', tmuxSocket=self.metadata['tmuxSocket'],
                                        interactions=[] if self.mode == 'unsupported' else self.records,
                                        detail='Native APIs unsupported.' if self.mode == 'unsupported' else '')
                        if self.mode != 'old':
                            response['activity'] = self.activity
                        response.update(self.snapshot_fields)
                        if self.mode == 'snapshot-drop':
                            continue
                        if self.mode == 'snapshot-malformed':
                            client.sendall(b'{bad}\n')
                            continue
                        if self.mode == 'snapshot-oversize':
                            client.sendall(b'x' * (attention.MAX_BYTES + 1))
                            continue
                    else:
                        answer = request['answer']
                        if answer['responseID'] not in self.ledger:
                            self.delivered += 1
                            status = 'accepted' if answer['revision'] == self.record['revision'] else 'stale'
                            self.ledger[answer['responseID']] = dict(version=1, responseID=answer['responseID'],
                                                                   requestID=answer['id'], revision=answer['revision'],
                                                                   status=status, detail='Native receipt.')
                        response = copy.deepcopy(self.ledger[answer['responseID']])
                        if self.mode == 'drop':
                            continue
                        if self.mode == 'correlation':
                            response['responseID'] = str(uuid.uuid4())
                        if self.mode == 'long-detail':
                            response['detail'] = '\x00' * 20000
                        if self.mode == 'malformed':
                            client.sendall(b'{bad}\n')
                            continue
                        if self.mode == 'oversize':
                            client.sendall(b'x' * (attention.MAX_BYTES + 1))
                            continue
                    client.sendall(attention.encode(response) + b'\n')
                except (OSError, ValueError, KeyError):
                    continue

    def close(self):
        self.stop.set()
        self.socket.close()
        self.tmux.close()
        self.thread.join(timeout=2)


class AttentionTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix='da-', dir='/tmp')
        self.addCleanup(self.directory.cleanup)
        self.root = self.directory.name
        os.chmod(self.root, 0o700)
        self.endpoint = Endpoint(self.root)
        self.addCleanup(self.endpoint.close)
        self.panes = {'%1': self.endpoint.pane}
        self.inventory = mock.patch.object(attention, 'inventory', side_effect=lambda _: (copy.deepcopy(self.panes), ''))
        self.inventory.start()
        self.addCleanup(self.inventory.stop)
        self.tree = mock.patch.object(attention, 'process_tree', return_value={200: 150, 150: 1, 1: 0})
        self.tree.start()
        self.addCleanup(self.tree.stop)

    def captured(self):
        value = copy.deepcopy(self.endpoint.record)
        value.update({key: self.endpoint.pane[key] for key in
                      ('paneID', 'sessionID', 'serverPID', 'serverStarted', 'sessionCreated')})
        value.update(instanceID=self.endpoint.instance, harnessSessionID=self.endpoint.session)
        return value

    def request(self, **fields):
        request = dict(responseID=str(uuid.uuid4()), interaction=self.captured(), choiceID='first')
        request.update(fields)
        return request

    def reporter(self, activity='idle'):
        value = {key: self.endpoint.pane[key] for key in
                 ('paneID', 'sessionID', 'serverPID', 'serverStarted', 'sessionCreated')}
        value.update(instanceID=self.endpoint.instance, activity=activity)
        return value

    def test_snapshot_decorates_actual_records_and_never_exposes_token(self):
        result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [self.captured()])
        self.assertEqual(result['reporters'], [self.reporter()])
        self.assertEqual(result['detail'], '')
        encoded = attention.encode(result)
        self.assertNotIn(self.endpoint.token.encode(), encoded)
        self.assertNotIn(b'tmuxSocket', encoded)
        self.assertNotIn(b'"pid"', encoded)

    def test_snapshot_reports_unsupported_instead_of_fabricating_cards(self):
        self.endpoint.mode = 'unsupported'
        self.endpoint.session = ''
        result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertEqual(result['reporters'], [self.reporter()])
        self.assertIn('unsupported', result['detail'])

    def test_empty_interactions_do_not_infer_idle_or_native_support(self):
        self.endpoint.records = []
        for activity in ('idle', 'working', 'waiting', 'done', None):
            with self.subTest(activity=activity):
                self.endpoint.activity = activity
                result = attention.snapshot(self.root)
                self.assertEqual(result['reporters'], [self.reporter(activity)])
                self.assertEqual(result['interactions'], [])
                self.assertEqual(result['detail'], '')

    def test_old_endpoint_preserves_interactions_without_fabricating_activity(self):
        self.endpoint.mode = 'old'
        result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [self.reporter(None)])
        self.assertEqual(result['interactions'], [self.captured()])
        self.endpoint.records = []
        result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [self.reporter(None)])
        self.assertEqual(result['interactions'], [])

    def test_invalid_activity_never_counts_as_verified_coverage(self):
        for activity in ('', 'busy', 'IDLE', 0, True, [], {}):
            with self.subTest(activity=activity):
                self.endpoint.activity = activity
                result = attention.snapshot(self.root)
                self.assertEqual(result['reporters'], [])
                self.assertEqual(result['interactions'], [])
                self.assertIn('Invalid reporter activity', result['detail'])

    def test_failed_or_unauthenticated_snapshot_never_counts_as_coverage(self):
        for mode in ('snapshot-drop', 'snapshot-malformed', 'snapshot-oversize'):
            with self.subTest(mode=mode):
                self.endpoint.mode = mode
                result = attention.snapshot(self.root)
                self.assertEqual(result['reporters'], [])
                self.assertEqual(result['interactions'], [])
                self.assertTrue(result['detail'])
        self.endpoint.mode = 'normal'
        self.endpoint.metadata['token'] = 'cd' * 32
        self.endpoint.save()
        result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [])
        self.assertEqual(result['interactions'], [])
        self.assertNotIn(self.endpoint.metadata['token'], attention.encode(result).decode())

    def test_mismatched_snapshot_identity_never_counts_as_coverage(self):
        for fields in ({'instanceID': str(uuid.uuid4())}, {'paneID': '%99'},
                       {'tmuxSocket': '/different/socket'}, {'version': 2}):
            with self.subTest(fields=fields):
                self.endpoint.snapshot_fields = fields
                result = attention.snapshot(self.root)
                self.assertEqual(result['reporters'], [])
                self.assertEqual(result['interactions'], [])
                self.assertTrue(result['detail'])

    def test_expired_dead_or_missing_endpoint_never_counts_as_coverage(self):
        with mock.patch.object(attention, 'TOTAL_TIMEOUT', 0):
            result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [])
        self.assertIn('deadline', result['detail'])
        with mock.patch.object(attention, 'process_tree', return_value={150: 1, 1: 0}):
            result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [])
        self.assertIn('not live', result['detail'])
        self.assertEqual(self.endpoint.requests, [])
        self.endpoint.close()
        self.assertEqual(attention.snapshot(self.root)['reporters'], [])
        self.assertEqual(attention.snapshot(os.path.join(self.root, 'missing'))['reporters'], [])

    def test_missing_pane_or_changed_process_lifetime_never_counts_as_coverage(self):
        original = copy.deepcopy(self.endpoint.pane)
        for key in ('serverPID', 'serverStarted', 'panePID'):
            with self.subTest(key=key):
                self.panes['%1'] = dict(original, **{key: original[key] + 1})
                result = attention.snapshot(self.root)
                self.assertEqual(result['reporters'], [])
                self.assertEqual(result['interactions'], [])
        self.panes.clear()
        self.assertEqual(attention.snapshot(self.root)['reporters'], [])
        self.assertEqual(self.endpoint.requests, [])

    def test_reporters_remain_when_native_records_are_invalid_or_over_limit(self):
        self.endpoint.record['options'] = 'invalid'
        result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [self.reporter()])
        self.assertEqual(result['interactions'], [])
        with mock.patch.object(attention, 'MAX_RECORDS', 0):
            result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [self.reporter()])
        self.assertEqual(result['interactions'], [])

    def test_reporter_count_and_snapshot_bytes_are_bounded(self):
        instances = [str(uuid.uuid4()) for _ in range(129)]
        metadata = {instance + '.json': dict(self.endpoint.metadata, instanceID=instance) for instance in instances}
        def exchange(_, item, request, deadline):
            return dict(version=1, instanceID=item['instanceID'], harnessSessionID='',
                        paneID='%1', tmuxSocket=item['tmuxSocket'], activity='idle', interactions=[], detail='')
        with mock.patch.object(attention.Store, 'discover', return_value=(list(metadata), False)), \
                mock.patch.object(attention.Store, 'metadata', side_effect=metadata.__getitem__), \
                mock.patch.object(attention.Store, 'exchange', autospec=True, side_effect=exchange):
            result = attention.snapshot(self.root)
            self.assertEqual(len(result['reporters']), 128)
            self.assertIn('coverage is incomplete', result['detail'])
            self.assertLessEqual(len(attention.encode(result)), attention.MAX_BYTES)
            with mock.patch.object(attention, 'MAX_BYTES', 33000):
                result = attention.snapshot(self.root)
            self.assertLess(len(result['reporters']), 128)
            self.assertIn('byte limit', result['detail'])
            self.assertLessEqual(len(attention.encode(result)), 33000)

    def test_snapshot_detail_leaves_room_for_bounded_reporters_and_records(self):
        self.endpoint.snapshot_fields = {'detail': '\U0001d11e' * 4096}
        result = attention.snapshot(self.root)
        self.assertEqual(result['reporters'], [self.reporter()])
        self.assertEqual(result['interactions'], [self.captured()])
        self.assertLessEqual(len(result['detail'].encode('utf-8')), 4096)
        self.assertLessEqual(len(attention.encode(result['detail'])), 8192)
        self.assertLessEqual(len(attention.encode(result)), attention.MAX_BYTES)

    def test_malformed_metadata_is_omitted_with_detail(self):
        with open(self.endpoint.file, 'w') as stream:
            stream.write('{bad')
        result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertEqual(result['reporters'], [])
        self.assertIn('Malformed JSON', result['detail'])
        self.assertEqual(self.endpoint.requests, [])

    def test_duplicate_json_keys_are_rejected(self):
        with self.assertRaises(attention.Invalid):
            attention.decode(b'{"version":1,"version":1}')

    def test_symlinked_metadata_and_socket_are_not_followed(self):
        original = self.endpoint.file + '.saved'
        os.rename(self.endpoint.file, original)
        os.symlink(original, self.endpoint.file)
        result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertTrue(result['detail'])
        os.unlink(self.endpoint.file)
        os.rename(original, self.endpoint.file)
        os.rename(self.endpoint.path, self.endpoint.path + '.saved')
        os.symlink(self.endpoint.path + '.saved', self.endpoint.path)
        result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertIn('Unsafe', result['detail'])
        self.assertEqual(self.endpoint.requests, [])

    def test_permissive_root_and_metadata_are_rejected_without_repair(self):
        os.chmod(self.root, 0o755)
        self.assertEqual(attention.snapshot(self.root)['interactions'], [])
        self.assertEqual(stat.S_IMODE(os.stat(self.root).st_mode), 0o755)
        os.chmod(self.root, 0o700)
        os.chmod(self.endpoint.file, 0o644)
        self.assertEqual(attention.snapshot(self.root)['interactions'], [])
        self.assertEqual(stat.S_IMODE(os.stat(self.endpoint.file).st_mode), 0o644)
        self.assertEqual(self.endpoint.requests, [])

    def test_foreign_owner_and_hardlinks_are_rejected(self):
        st = os.stat(self.endpoint.file)
        foreign = mock.Mock(st_uid=os.getuid() + 1, st_mode=st.st_mode, st_nlink=1)
        with self.assertRaises(attention.Invalid):
            attention.checked_stat(foreign, 'file')
        os.link(self.endpoint.file, self.endpoint.file + '.link')
        result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertIn('Hard-linked', result['detail'])

    def test_symlink_root_is_rejected(self):
        alias = self.root + '-link'
        os.symlink(self.root, alias)
        self.addCleanup(os.unlink, alias)
        self.assertEqual(attention.snapshot(alias)['interactions'], [])
        self.assertEqual(self.endpoint.requests, [])

    def test_wrong_server_lifetime_and_non_descendant_process_are_omitted(self):
        self.panes['%1']['serverStarted'] += 1
        self.assertEqual(attention.snapshot(self.root)['interactions'], [])
        self.panes['%1']['serverStarted'] -= 1
        with mock.patch.object(attention, 'process_tree', return_value={200: 999, 150: 1}):
            result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertEqual(result['reporters'], [])
        self.assertIn('not live', result['detail'])
        self.assertEqual(self.endpoint.requests, [])

    def test_endpoint_filename_cannot_escape_root(self):
        self.endpoint.metadata['endpoint'] = '../../escape.sock'
        self.endpoint.save()
        self.assertEqual(attention.snapshot(self.root)['interactions'], [])
        self.assertEqual(self.endpoint.requests, [])

    def test_accepted_and_duplicate_answers_preserve_correlation(self):
        request = self.request()
        first = attention.respond(request, self.root)
        second = attention.respond(request, self.root)
        self.assertEqual(first, second)
        self.assertEqual(first['status'], 'accepted')
        self.assertEqual(first['responseID'], request['responseID'])
        self.assertEqual(first['requestID'], request['interaction']['id'])
        self.assertEqual(first['revision'], request['interaction']['revision'])
        self.assertEqual(self.endpoint.delivered, 1)

    def test_identity_only_captured_interaction_is_answerable(self):
        interaction = {key: value for key, value in self.captured().items() if key in
                       ('id', 'revision', 'instanceID', 'harnessSessionID', 'paneID', 'sessionID',
                        'serverPID', 'serverStarted', 'sessionCreated')}
        request = self.request(interaction=interaction)
        result = attention.respond(request, self.root)
        self.assertEqual(result['status'], 'accepted')
        self.assertEqual((result['responseID'], result['requestID'], result['revision']),
                         (request['responseID'], 'question-1', 'revision-1'))
        self.assertEqual(self.endpoint.delivered, 1)

    def test_delivery_never_starts_without_a_full_receipt_budget(self):
        with mock.patch.object(attention, 'TOTAL_TIMEOUT', attention.TIMEOUT - 0.5):
            result = attention.respond(self.request(), self.root)
        self.assertEqual(result['status'], 'rejected')
        self.assertIn('nothing was sent', result['detail'])
        self.assertEqual([request['op'] for request in self.endpoint.requests], ['snapshot'])
        self.assertEqual(self.endpoint.delivered, 0)

    def test_native_stale_revision_is_not_overridden(self):
        request = self.request()
        self.endpoint.record['revision'] = 'new-revision'
        self.assertEqual(attention.respond(request, self.root)['status'], 'stale')

    def test_captured_tmux_or_harness_session_cannot_be_retargeted(self):
        for key, replacement in [('sessionID', '$999'), ('serverPID', 999), ('serverStarted', 999),
                                 ('sessionCreated', 999), ('harnessSessionID', 'different')]:
            with self.subTest(key=key):
                request = self.request()
                request['interaction'][key] = replacement
                self.assertEqual(attention.respond(request, self.root)['status'], 'stale')
        self.assertEqual(self.endpoint.delivered, 0)

    def test_session_change_during_preflight_prevents_dispatch(self):
        current = copy.deepcopy(self.panes)
        changed = copy.deepcopy(current)
        changed['%1']['sessionID'] = '$44'
        with mock.patch.object(attention, 'inventory', side_effect=[(current, ''), (changed, '')]):
            result = attention.respond(self.request(), self.root)
        self.assertEqual(result['status'], 'stale')
        self.assertEqual(self.endpoint.delivered, 0)

    def test_drop_malformed_oversize_and_uncorrelated_receipts_are_uncertain_without_retry(self):
        for mode in ('drop', 'malformed', 'oversize', 'correlation'):
            with self.subTest(mode=mode):
                self.endpoint.mode = mode
                before = self.endpoint.delivered
                result = attention.respond(self.request(), self.root)
                self.assertEqual(result['status'], 'uncertain')
                self.assertEqual(self.endpoint.delivered, before + 1)

    def test_refused_connection_is_definite_and_never_dispatched(self):
        self.endpoint.close()
        result = attention.respond(self.request(), self.root)
        self.assertIn(result['status'], ('stale', 'rejected'))
        self.assertEqual(self.endpoint.delivered, 0)

    def test_form_is_data_and_invalid_values_are_not_dispatched(self):
        payload = {'name': '$(touch /not-executed);\n"quotes"', 'count': 3, 'tags': ['a', 'b']}
        request = self.request()
        del request['choiceID']
        request['formJSON'] = json.dumps(payload)
        result = attention.respond(request, self.root)
        self.assertEqual(result['status'], 'accepted')
        self.assertEqual(self.endpoint.requests[-1]['answer']['formValues'], payload)
        for invalid in ('[]', '{"x":true}', '{"x":null}', '{"x":{}}', '{"x":NaN}'):
            request['formJSON'] = invalid
            self.assertEqual(attention.respond(request, self.root)['status'], 'rejected')
        self.assertEqual(self.endpoint.delivered, 1)

    def test_exactly_one_answer_and_valid_uuid_are_required(self):
        request = self.request(text='and choice')
        self.assertEqual(attention.respond(request, self.root)['status'], 'rejected')
        request = self.request(responseID='not-a-uuid')
        self.assertEqual(attention.respond(request, self.root)['status'], 'rejected')
        self.assertEqual(self.endpoint.requests, [])

    def test_record_and_discovery_limits_are_explicit(self):
        with mock.patch.object(attention, 'MAX_RECORDS', 0):
            result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertIn('incomplete', result['detail'])
        with mock.patch.object(attention, 'MAX_ENDPOINTS', 0):
            result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertEqual(result['reporters'], [])
        self.assertIn('incomplete', result['detail'])

    def test_native_payload_is_validated_and_optional_nulls_are_omitted(self):
        self.endpoint.record.update(formHTML=None, suggestedReply=None)
        self.assertEqual(len(attention.snapshot(self.root)['interactions']), 1)
        self.endpoint.record['options'] = 'not an array'
        result = attention.snapshot(self.root)
        self.assertEqual(result['interactions'], [])
        self.assertIn('Malformed native', result['detail'])

    def test_invalid_native_rows_preserve_valid_siblings_at_swift_wire_bounds(self):
        invalid_fields = [
            {'id': 'é' * 129}, {'revision': 'bad\nrevision'}, {'id': 'bad\u200erequest'},
            {'title': 'é' * 2049}, {'context': 'é' * 32769},
            {'suggestedReply': 'é' * 16385}, {'formHTML': 'é' * 32769},
            {'updatedAt': 0}, {'updatedAt': 12347.5}, {'updatedAt': 12347.0},
            {'updatedAt': 9223372036854775808}, {'updatedAt': True},
            {'options': [{'id': str(i), 'label': 'Choice'} for i in range(65)]},
            {'options': [{'id': 'é' * 129, 'label': 'Choice'}]},
            {'options': [{'id': 'bad\noption', 'label': 'Choice'}]},
            {'options': [{'id': 'first', 'label': ''}]},
            {'options': [{'id': 'first', 'label': 'é' * 2049}]},
            {'options': [{'id': 'same', 'label': 'One'}, {'id': 'same', 'label': 'Two'}]},
            {'options': [{'id': 'é', 'label': 'One'}, {'id': 'e\u0301', 'label': 'Two'}]},
            {'kind': 'suggestion', 'suggestedReply': ''},
            {'kind': 'suggestion', 'suggestedReply': None},
            {'options': [], 'formHTML': ''}, {'kind': 'approval', 'options': [], 'formHTML': None},
            {'title': '\ud800'},
        ]
        for fields in invalid_fields:
            with self.subTest(fields=list(fields)):
                invalid = dict(copy.deepcopy(self.endpoint.record), **fields)
                self.endpoint.records = [invalid, self.endpoint.record]
                result = attention.snapshot(self.root)
                self.assertEqual(result['interactions'], [self.captured()])
                self.assertIn('Malformed native interaction omitted', result['detail'])
                self.assertIn('incomplete', result['detail'])

    def test_exact_utf8_boundaries_and_nonrespondable_empty_surfaces_are_valid(self):
        record = dict(self.endpoint.record, id='é' * 128, revision='r' * 256, title='é' * 2048,
                      context='é' * 32768, suggestedReply='é' * 16384, formHTML='é' * 32768,
                      options=[{'id': 'é' * 128, 'label': 'é' * 2048}])
        self.assertEqual(attention.native_record(record), record)
        for kind in ('suggestion', 'question', 'approval'):
            record = dict(self.endpoint.record, kind=kind, canRespond=False, options=[])
            self.assertEqual(attention.native_record(record), record)

    def test_invalid_harness_identifiers_are_explicit_and_never_emitted(self):
        for session in ('', 'é' * 129, 'bad\nsession', 'bad\u200esession'):
            with self.subTest(session=session):
                self.endpoint.session = session
                result = attention.snapshot(self.root)
                self.assertEqual(result['interactions'], [])
                self.assertIn('Invalid harness session identity', result['detail'])
        self.endpoint.session = 'é' * 128
        self.assertEqual(len(attention.snapshot(self.root)['interactions']), 1)

    def test_duplicate_request_keys_are_omitted_without_poisoning_siblings(self):
        sibling = dict(self.endpoint.record, id='question-two')
        next_revision = dict(self.endpoint.record, revision='revision-two')
        self.endpoint.records = [self.endpoint.record, copy.deepcopy(self.endpoint.record), sibling, next_revision]
        result = attention.snapshot(self.root)
        self.assertEqual([(row['id'], row['revision']) for row in result['interactions']],
                         [('question-1', 'revision-1'), ('question-two', 'revision-1'), ('question-1', 'revision-two')])
        self.assertIn('Duplicate native interaction omitted', result['detail'])
        self.assertIn('incomplete', result['detail'])
        self.endpoint.records = [dict(self.endpoint.record, id='a\u0301\u0327'),
                                 dict(self.endpoint.record, id='a\u0327\u0301'), sibling]
        result = attention.snapshot(self.root)
        self.assertEqual(len(result['interactions']), 2)
        self.assertIn('Duplicate native interaction omitted', result['detail'])

    def test_receipt_detail_caps_utf8_and_escaped_frame_without_changing_status(self):
        self.endpoint.mode = 'long-detail'
        request = self.request()
        result = attention.respond(request, self.root)
        self.assertEqual(result['status'], 'accepted')
        self.assertEqual(result['responseID'], request['responseID'])
        self.assertLessEqual(len(result['detail'].encode('utf-8')), 4096)
        self.assertLessEqual(len(attention.encode(result)), 16384)
        self.assertEqual(self.endpoint.delivered, 1)
        for value in ('é' * 4096, '\U0001d11e' * 2048, '\x00' * 4096):
            detail = attention.bounded_detail(value)
            self.assertLessEqual(len(detail.encode('utf-8')), 4096)
            self.assertLessEqual(len(attention.encode(detail)), 8192)

    def test_inventory_uses_fixed_argv_and_rejects_ambiguous_linked_panes(self):
        self.inventory.stop()
        rows = '%1\t$2\t100\t12345\t12346\t/tmp/tmux/default\t150\n'
        with mock.patch.object(attention, 'command', return_value=rows) as command:
            panes, detail = attention.inventory(time.monotonic() + 3)
            self.assertEqual(panes['%1']['sessionID'], '$2')
            self.assertEqual(command.call_args.args[0][:7], ['tmux', '-u', '-N', '-L', 'default', 'list-panes', '-a'])
            self.assertEqual(detail, '')
        with mock.patch.object(attention, 'command', return_value=rows + rows.replace('$2', '$3')):
            panes, detail = attention.inventory(time.monotonic() + 3)
            self.assertEqual(panes, {})
            self.assertIn('Ambiguous', detail)


if __name__ == '__main__':
    unittest.main()
