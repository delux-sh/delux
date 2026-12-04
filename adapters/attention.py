#!/usr/bin/env python3
"""Private same-user OMP attention bridge. JSON stdin/stdout; never shell input."""
import json
import math
import os
import re
import select
import selectors
import socket
import stat
import subprocess
import sys
import time
import unicodedata

VERSION = 1
MAX_BYTES = 1024 * 1024
MAX_RECORDS = 128
MAX_ENDPOINTS = 128
MAX_ENTRIES = 512
TIMEOUT = 3.0
TOTAL_TIMEOUT = 12.0
ROOT = '/tmp/delux-attention-{}'.format(os.getuid())
UUID = re.compile(r'^[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$')
PANE = re.compile(r'^%[0-9]+$')
SESSION = re.compile(r'^\$[0-9]+$')


class Invalid(Exception):
    pass


class Stale(Invalid):
    pass


class DeliveryUnknown(Exception):
    pass


def require(condition, detail, error=Invalid):
    if not condition:
        raise error(detail)


def text(value, maximum=4096, empty=False):
    return isinstance(value, str) and (empty or bool(value)) and len(value) <= maximum and '\x00' not in value


def wire_text(value, maximum, empty=True):
    if not isinstance(value, str) or (not empty and not value):
        return False
    try:
        return len(value.encode('utf-8')) <= maximum
    except UnicodeError:
        return False


def identifier(value):
    return wire_text(value, 256, False) and not any(unicodedata.category(char) in ('Cc', 'Cf') for char in value)


def bounded_detail(value):
    # Bound both Unicode content and JSON escaping so the entire correlated
    # receipt stays below the client's 16KiB frame limit.
    value = value.encode('utf-8', 'replace')[:4096].decode('utf-8', 'ignore')
    while len(encode(value)) > 8192:
        value = value[:-256]
    return value


def integer(value):
    return type(value) is int and 0 < value <= 9007199254740991


def encode(value):
    return json.dumps(value, ensure_ascii=True, separators=(',', ':'), allow_nan=False).encode('ascii')


def decode(data):
    def pairs(items):
        result = {}
        for key, value in items:
            require(key not in result, 'Duplicate JSON key.')
            result[key] = value
        return result
    try:
        return json.loads(data, object_pairs_hook=pairs,
                          parse_constant=lambda _: (_ for _ in ()).throw(Invalid('Nonfinite JSON number.')))
    except (ValueError, UnicodeError, RecursionError) as error:
        raise Invalid('Malformed JSON.') from error


def command(args, deadline, maximum=MAX_BYTES):
    """Bound both time and captured stdout, without a shell or unbounded communicate()."""
    remaining = min(TIMEOUT, deadline - time.monotonic())
    require(remaining > 0, 'Attention inventory deadline reached; results are incomplete.')
    try:
        child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                 stderr=subprocess.DEVNULL)
    except OSError as error:
        raise Invalid('Required inventory command is unavailable.') from error
    end = time.monotonic() + remaining
    data = bytearray()
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(child.stdout, selectors.EVENT_READ)
            while True:
                wait = end - time.monotonic()
                require(wait > 0, 'Attention inventory command timed out.')
                require(selector.select(wait), 'Attention inventory command timed out.')
                chunk = os.read(child.stdout.fileno(), min(65536, maximum + 1 - len(data)))
                if not chunk:
                    break
                data.extend(chunk)
                require(len(data) <= maximum, 'Attention inventory byte limit reached; results are incomplete.')
        try:
            code = child.wait(timeout=max(0.001, end - time.monotonic()))
        except subprocess.TimeoutExpired as error:
            raise Invalid('Attention inventory command timed out.') from error
        require(code == 0, 'Default tmux/process inventory is unavailable.')
        try:
            return data.decode('utf-8', 'strict')
        except UnicodeError as error:
            raise Invalid('Invalid inventory encoding.') from error
    finally:
        if child.poll() is None:
            child.kill()
        child.wait()
        child.stdout.close()


def inventory(deadline):
    rows = command(['tmux', '-u', '-N', '-L', 'default', 'list-panes', '-a', '-F',
                    '#{pane_id}\t#{session_id}\t#{pid}\t#{start_time}\t#{session_created}\t#{socket_path}\t#{pane_pid}'], deadline)
    panes = {}
    ambiguous = set()
    for line in rows.splitlines():
        fields = line.split('\t')
        require(len(fields) == 7 and PANE.fullmatch(fields[0]) and SESSION.fullmatch(fields[1]),
                'Malformed default tmux inventory.')
        require(all(re.fullmatch(r'[1-9][0-9]*', fields[i]) for i in (2, 3, 4, 6)) and
                fields[5].startswith('/') and text(fields[5]), 'Malformed tmux lifetime identity.')
        row = dict(paneID=fields[0], sessionID=fields[1], serverPID=int(fields[2]),
                   serverStarted=int(fields[3]), sessionCreated=int(fields[4]),
                   tmuxSocket=fields[5], panePID=int(fields[6]))
        if fields[0] in panes and panes[fields[0]] != row:
            ambiguous.add(fields[0])
        panes[fields[0]] = row
        require(len(panes) <= 4096, 'Default tmux pane limit reached; inventory is incomplete.')
    # Linked windows can make a pane belong to multiple sessions. Do not guess one.
    for pane in ambiguous:
        del panes[pane]
    return panes, ('Ambiguous linked panes were omitted.' if ambiguous else '')


def process_tree(deadline):
    rows = command(['ps', '-ax', '-o', 'pid=,ppid='], deadline, 2 * MAX_BYTES)
    tree = {}
    for row in rows.splitlines():
        fields = row.split()
        require(len(fields) == 2 and all(v.isdigit() for v in fields), 'Malformed process inventory.')
        tree[int(fields[0])] = int(fields[1])
    return tree


def descendant(pid, ancestor, tree):
    seen = set()
    while pid > 0 and pid not in seen and len(seen) < 256:
        if pid == ancestor:
            return pid in tree
        seen.add(pid)
        pid = tree.get(pid, 0)
    return False


def checked_stat(st, kind):
    predicate = {'directory': stat.S_ISDIR, 'file': stat.S_ISREG, 'socket': stat.S_ISSOCK}[kind]
    require(st.st_uid == os.getuid() and stat.S_IMODE(st.st_mode) == (0o700 if kind == 'directory' else 0o600)
            and predicate(st.st_mode), 'Unsafe attention {} ownership, mode or type.'.format(kind))
    if kind == 'file':
        require(st.st_nlink == 1, 'Hard-linked attention metadata is not allowed.')


class Store:
    def __init__(self, root=ROOT):
        self.root = root
        self.fd = None

    def __enter__(self):
        try:
            self.fd = os.open(self.root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            checked_stat(os.fstat(self.fd), 'directory')
            self.check_root()
            return self
        except BaseException:
            self.__exit__(None, None, None)
            raise

    def __exit__(self, *_):
        if self.fd is not None:
            os.close(self.fd)
            self.fd = None

    def check_root(self):
        current = os.stat(self.root, follow_symlinks=False)
        checked_stat(current, 'directory')
        opened = os.fstat(self.fd)
        require((current.st_dev, current.st_ino) == (opened.st_dev, opened.st_ino), 'Attention directory changed.')

    def metadata(self, name):
        require(re.fullmatch(r'[0-9a-fA-F-]{36}\.json', name) is not None, 'Invalid endpoint filename.')
        self.check_root()
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=self.fd)
        try:
            st = os.fstat(fd)
            checked_stat(st, 'file')
            require(st.st_size <= 16384, 'Attention metadata is too large.')
            data = os.read(fd, 16385)
            require(len(data) <= 16384, 'Attention metadata is too large.')
            value = decode(data)
        finally:
            os.close(fd)
        require(isinstance(value, dict) and type(value.get('version')) is int and value['version'] == VERSION,
                'Unsupported attention metadata version.')
        instance = value.get('instanceID')
        require(text(instance) and UUID.fullmatch(instance) and name == instance + '.json', 'Invalid endpoint instance identity.')
        require(value.get('endpoint') == instance + '.sock' and
                text(value.get('token')) and re.fullmatch(r'[0-9a-f]{64}', value['token']), 'Invalid private endpoint authentication.')
        require(text(value.get('paneID')) and PANE.fullmatch(value['paneID']) and
                text(value.get('tmuxSocket')) and value['tmuxSocket'].startswith('/') and
                all(integer(value.get(key)) for key in ('pid', 'serverPID', 'serverStarted', 'panePID')),
                'Invalid endpoint process identity.')
        require(len(os.fsencode(os.path.join(self.root, value['endpoint']))) <= 100, 'Attention socket path is too long.')
        checked_stat(os.stat(value['endpoint'], dir_fd=self.fd, follow_symlinks=False), 'socket')
        return value

    def discover(self):
        names = []
        incomplete = False
        with os.scandir(self.fd) as entries:
            for index, entry in enumerate(entries):
                if index >= MAX_ENTRIES:
                    incomplete = True
                    break
                if entry.name.endswith('.json'):
                    if len(names) >= MAX_ENDPOINTS:
                        incomplete = True
                        break
                    names.append(entry.name)
        return sorted(names), incomplete

    def exchange(self, metadata, request, deadline, delivery=False):
        self.check_root()
        # Reload before every connect; never use a captured bearer with replacement metadata.
        current = self.metadata(metadata['instanceID'] + '.json')
        require(current == metadata, 'Attention endpoint metadata changed.')
        frame = encode(dict(request, version=VERSION, token=metadata['token'])) + b'\n'
        require(len(frame) <= MAX_BYTES, 'Attention request exceeds the byte limit.')
        # A delivery started on a starved deadline would turn a deliverable answer
        # into an uncertain one; refuse it while nothing has been sent.
        require(not delivery or deadline - time.monotonic() >= TIMEOUT,
                'Attention deadline reached before delivery; nothing was sent.')
        sent = False
        end = min(deadline, time.monotonic() + TIMEOUT)
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
                remaining = end - time.monotonic()
                require(remaining > 0, 'Attention endpoint deadline reached; results are incomplete.')
                client.settimeout(remaining)
                client.connect(os.path.join(self.root, metadata['endpoint']))
                # Once sendall starts a timeout/EOF is uncertain, even if no receipt arrived.
                sent = True
                client.sendall(frame)
                data = bytearray()
                while True:
                    remaining = end - time.monotonic()
                    require(remaining > 0, 'Attention endpoint timed out.')
                    client.settimeout(remaining)
                    chunk = client.recv(min(65536, MAX_BYTES + 1 - len(data)))
                    require(bool(chunk), 'Attention endpoint closed without a receipt.')
                    data.extend(chunk)
                    require(len(data) <= MAX_BYTES, 'Attention reply exceeds the byte limit.')
                    if b'\n' in chunk:
                        require(data.find(b'\n') == len(data) - 1, 'Malformed attention reply framing.')
                        result = decode(bytes(data[:-1]))
                        require(isinstance(result, dict) and type(result.get('version')) is int and result['version'] == VERSION,
                                'Invalid attention reply version.')
                        return result
        except (OSError, Invalid, ValueError, RecursionError) as error:
            if delivery and sent:
                raise DeliveryUnknown('Delivery may have occurred; no valid receipt was received. Do not retry automatically.') from error
            raise Invalid('Attention endpoint is unavailable or returned an invalid reply.') from error


def match_endpoint(metadata, panes, tree):
    pane = panes.get(metadata['paneID'])
    require(pane is not None, 'Endpoint pane is not in the default tmux session inventory.', Stale)
    require(os.path.realpath(metadata['tmuxSocket']) == os.path.realpath(pane['tmuxSocket']) and
            all(metadata[key] == pane[key] for key in ('serverPID', 'serverStarted', 'panePID')),
            'Endpoint tmux lifetime no longer matches.', Stale)
    st = os.stat(pane['tmuxSocket'], follow_symlinks=False)
    require(stat.S_ISSOCK(st.st_mode) and st.st_uid == os.getuid(), 'Unsafe default tmux server socket.')
    require(descendant(metadata['pid'], pane['panePID'], tree), 'Endpoint process is not live in its captured pane.', Stale)
    return pane


def native_record(value):
    require(isinstance(value, dict), 'Invalid native interaction.')
    require(all(identifier(value.get(key)) for key in ('id', 'revision')) and
            value.get('kind') in ('suggestion', 'question', 'approval') and
            wire_text(value.get('title'), 4096) and wire_text(value.get('context'), 65536) and
            type(value.get('canRespond')) is bool and type(value.get('updatedAt')) is int and
            0 < value['updatedAt'] <= 9223372036854775807, 'Invalid native interaction fields.')
    options = value.get('options')
    require(isinstance(options, list) and len(options) <= 64, 'Invalid native interaction options.')
    seen = set()
    for option in options:
        require(isinstance(option, dict) and identifier(option.get('id')) and wire_text(option.get('label'), 4096, False)
                and unicodedata.normalize('NFC', option['id']) not in seen, 'Invalid or duplicate native option.')
        seen.add(unicodedata.normalize('NFC', option['id']))
    result = {key: value[key] for key in ('id', 'revision', 'kind', 'title', 'context', 'updatedAt', 'canRespond')}
    result['options'] = [{'id': option['id'], 'label': option['label']} for option in options]
    for key, maximum in (('suggestedReply', 32768), ('formHTML', 65536)):
        if value.get(key) is not None:
            require(wire_text(value[key], maximum), 'Invalid native interaction content.')
            result[key] = value[key]
    if value['canRespond']:
        require(bool(result.get('suggestedReply')) if value['kind'] == 'suggestion'
                else bool(options) or bool(result.get('formHTML')), 'Native interaction has no executable answer surface.')
    return result


def snapshot_reply(reply, metadata):
    require(reply.get('instanceID') == metadata['instanceID'] and reply.get('paneID') == metadata['paneID'] and
            reply.get('tmuxSocket') == metadata['tmuxSocket'] and text(reply.get('harnessSessionID'), empty=True) and
            text(reply.get('detail'), 65536, True) and isinstance(reply.get('interactions'), list),
            'Attention snapshot identity or shape is invalid.')
    require(not reply['interactions'] or identifier(reply['harnessSessionID']), 'Invalid harness session identity; snapshot is incomplete.')
    require(reply.get('activity') in (None, 'idle', 'working', 'waiting', 'done'), 'Invalid reporter activity.')
    return reply


def snapshot(root=ROOT):
    result = {'version': VERSION, 'interactions': [], 'reporters': [], 'detail': ''}
    notes = []
    request_keys = set()
    deadline = time.monotonic() + TOTAL_TIMEOUT
    try:
        panes, detail = inventory(deadline)
        if detail:
            notes.append(detail)
        tree = process_tree(deadline)
        with Store(root) as store:
            names, incomplete = store.discover()
            if incomplete:
                notes.append('Endpoint discovery limit reached; snapshot is incomplete.')
            if not names:
                notes.append('No private attention endpoints are published. Install the adapter and use a host with native attention support.')
            for name in names:
                if time.monotonic() >= deadline:
                    notes.append('Attention snapshot deadline reached; snapshot is incomplete.')
                    break
                try:
                    metadata = store.metadata(name)
                    pane = match_endpoint(metadata, panes, tree)
                    reply = snapshot_reply(store.exchange(metadata, {'op': 'snapshot'}, deadline), metadata)
                    # Coverage proves this authenticated endpoint is live, not that
                    # its host supports native interactions or remote responses.
                    reporter = {key: pane[key] for key in
                                ('paneID', 'sessionID', 'serverPID', 'serverStarted', 'sessionCreated')}
                    reporter.update(instanceID=metadata['instanceID'], activity=reply.get('activity'))
                    if len(result['reporters']) >= MAX_ENDPOINTS or len(encode(result)) + len(encode(reporter)) > MAX_BYTES - 32768:
                        notes.append('Reporter count or byte limit reached; coverage is incomplete.')
                    else:
                        result['reporters'].append(reporter)
                    if reply['detail']:
                        notes.append(reply['detail'])
                    if len(reply['interactions']) > MAX_RECORDS:
                        notes.append('Native interaction limit reached; snapshot is incomplete.')
                    for value in reply['interactions'][:MAX_RECORDS]:
                        try:
                            record = native_record(value)
                            record.update({key: pane[key] for key in ('paneID', 'sessionID', 'serverPID', 'serverStarted', 'sessionCreated')})
                            record.update(instanceID=metadata['instanceID'], harnessSessionID=reply['harnessSessionID'])
                            # Swift String equality is canonically equivalent; its
                            # requestKey includes each original UTF-8 byte length.
                            request_key = tuple((len(record[key].encode('utf-8')), unicodedata.normalize('NFC', record[key]))
                                                for key in ('instanceID', 'harnessSessionID', 'id', 'revision'))
                            if request_key in request_keys:
                                notes.append('Duplicate native interaction omitted; snapshot is incomplete.')
                                continue
                            if len(result['interactions']) >= MAX_RECORDS or len(encode(result)) + len(encode(record)) > MAX_BYTES - 32768:
                                notes.append('Interaction count or byte limit reached; snapshot is incomplete.')
                                break
                            result['interactions'].append(record)
                            request_keys.add(request_key)
                        except (Invalid, ValueError, OverflowError, RecursionError):
                            notes.append('Malformed native interaction omitted; snapshot is incomplete.')
                except (Invalid, OSError, ValueError, RecursionError) as error:
                    notes.append(str(error) if isinstance(error, Invalid) else 'Unsafe or unavailable endpoint omitted; snapshot is incomplete.')
    except FileNotFoundError:
        notes.append('No private attention endpoint directory is available.')
    except (Invalid, OSError, ValueError, RecursionError) as error:
        notes.append(str(error) if isinstance(error, Invalid) else 'Attention inventory is unavailable or unsafe.')
    # Only deliberately authored messages/native detail reach stdout, never metadata or exception paths.
    result['detail'] = bounded_detail(' '.join(dict.fromkeys(notes)))
    return result


def captured_identity(interaction):
    require(isinstance(interaction, dict), 'Missing captured interaction.')
    require(text(interaction.get('instanceID')) and UUID.fullmatch(interaction['instanceID']) and
            identifier(interaction.get('harnessSessionID')) and text(interaction.get('paneID')) and PANE.fullmatch(interaction['paneID']) and
            text(interaction.get('sessionID')) and SESSION.fullmatch(interaction['sessionID']) and
            all(integer(interaction.get(key)) for key in ('serverPID', 'serverStarted', 'sessionCreated')) and
            all(identifier(interaction.get(key)) for key in ('id', 'revision')), 'Invalid captured attention identity.')


def answer_payload(request):
    require(isinstance(request, dict) and text(request.get('responseID')) and UUID.fullmatch(request['responseID']),
            'A UUID responseID is required.')
    interaction = request.get('interaction')
    captured_identity(interaction)
    keys = [key for key in ('text', 'choiceID', 'formJSON') if key in request]
    require(len(keys) == 1, 'Exactly one text, choiceID or formJSON answer is required.')
    key = keys[0]
    require(text(request[key], 262144 if key == 'formJSON' else 65536, True), 'Invalid answer content.')
    answer = dict(responseID=request['responseID'], id=interaction['id'], revision=interaction['revision'])
    if key == 'formJSON':
        values = decode(request[key])
        require(isinstance(values, dict) and len(values) <= 128, 'Form answer must be a bounded JSON object.')
        for name, value in values.items():
            require(text(name, empty=True) and
                    (text(value, 65536, True) or
                     type(value) in (int, float) and math.isfinite(value) or
                     isinstance(value, list) and len(value) <= 128 and all(text(item, 65536, True) for item in value)),
                    'Form values must be strings, finite numbers or string arrays.')
        answer['formValues'] = values
    else:
        require(key != 'choiceID' or len(request[key]) <= 4096, 'Choice ID is too long.')
        answer[key] = request[key]
    return interaction, answer


def respond(request, root=ROOT):
    interaction = request.get('interaction', {}) if isinstance(request, dict) else {}
    interaction = interaction if isinstance(interaction, dict) else {}
    receipt = {'version': VERSION, 'responseID': request.get('responseID', '') if isinstance(request, dict) else '',
               'requestID': interaction.get('id', ''), 'revision': interaction.get('revision', ''),
               'status': 'rejected', 'detail': ''}
    try:
        interaction, answer = answer_payload(request)
        deadline = time.monotonic() + TOTAL_TIMEOUT
        panes, _ = inventory(deadline)
        tree = process_tree(deadline)
        with Store(root) as store:
            try:
                metadata = store.metadata(interaction['instanceID'] + '.json')
                pane = match_endpoint(metadata, panes, tree)
                require(all(interaction[key] == pane[key] for key in
                            ('paneID', 'sessionID', 'serverPID', 'serverStarted', 'sessionCreated')),
                        'The captured tmux session lifetime is no longer current.', Stale)
                current = snapshot_reply(store.exchange(metadata, {'op': 'snapshot'}, deadline), metadata)
                require(current['harnessSessionID'] == interaction['harnessSessionID'],
                        'The captured harness session is no longer current.', Stale)
                # Native delivery is authoritative for revision and duplicate-response admission.
                # Do not pre-reject a consumed interaction: a duplicate must retrieve its receipt.
                fresh_panes, _ = inventory(deadline)
                fresh_tree = process_tree(deadline)
                fresh = match_endpoint(metadata, fresh_panes, fresh_tree)
                require(fresh == pane, 'The tmux session changed before dispatch.', Stale)
            except (Stale, FileNotFoundError, ProcessLookupError) as error:
                receipt.update(status='stale', detail=str(error) if isinstance(error, Invalid) else 'The captured endpoint no longer exists.')
                return receipt
            result = store.exchange(metadata, dict(op='respond', instanceID=interaction['instanceID'],
                                    harnessSessionID=interaction['harnessSessionID'], answer=answer), deadline, delivery=True)
            if not (all(result.get(key) == receipt[key] for key in ('responseID', 'requestID', 'revision')) and
                    result.get('status') in ('accepted', 'stale', 'rejected', 'uncertain') and
                    isinstance(result.get('detail'), str)):
                receipt.update(status='uncertain', detail='Delivery returned an uncorrelated receipt; do not retry automatically.')
                return receipt
            receipt.update(status=result['status'], detail=bounded_detail(result['detail']))
    except DeliveryUnknown as error:
        receipt.update(status='uncertain', detail=str(error))
    except (Invalid, OSError, ValueError, OverflowError, RecursionError) as error:
        # A connect/metadata failure is definite (exchange raises DeliveryUnknown after send).
        receipt.update(status='rejected',
                       detail=str(error) if isinstance(error, Invalid) else 'Attention request could not be safely delivered.')
    return receipt


def read_stdin():
    end = time.monotonic() + TIMEOUT
    data = bytearray()
    # select(), unlike Linux epoll, also accepts redirected regular-file stdin.
    while True:
        remaining = end - time.monotonic()
        require(remaining > 0 and select.select([sys.stdin.fileno()], [], [], max(0, remaining))[0],
                'Attention answer stdin timed out.')
        chunk = os.read(sys.stdin.fileno(), min(65536, MAX_BYTES + 1 - len(data)))
        if not chunk:
            break
        data.extend(chunk)
        require(len(data) <= MAX_BYTES, 'Attention answer stdin exceeds the byte limit.')
    return decode(bytes(data))


def main():
    if sys.argv[1:] == ['snapshot']:
        result = snapshot()
    elif sys.argv[1:] == ['respond']:
        try:
            result = respond(read_stdin())
        except (Invalid, OSError, ValueError, RecursionError) as error:
            result = {'version': VERSION, 'responseID': '', 'requestID': '', 'revision': '', 'status': 'rejected',
                      'detail': str(error) if isinstance(error, Invalid) else 'Could not read the bounded answer stdin.'}
    else:
        result = {'version': VERSION, 'interactions': [], 'detail': 'Expected snapshot or respond.'}
    sys.stdout.buffer.write(encode(result) + b'\n')


if __name__ == '__main__':
    main()
