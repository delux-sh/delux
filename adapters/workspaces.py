"""Ephemeral, bounded workspace worker and shared OMP recorder persistence backend."""
import contextlib
import fcntl
import hashlib
import json
import os
import re
import selectors
import shlex
import shutil
import stat
import subprocess
import sys
import time

LIMIT = 768 * 1024
MAX_RECORDS = 128
MAX_WINDOWS = 32
MAX_PANES = 128
DEADLINE = None
MARKER = "// delux-workspaces adapter. Installed by Delux; reinstalling replaces this file."
SENTINEL = '"__DELUX_WORKSPACES_PYTHON__"'
HEX = re.compile(r"[0-9a-f]{64}\Z")


class WorkspaceError(Exception):
    pass


def require(value, message):
    if not value:
        raise WorkspaceError(message)


def text(value, maximum=4096, empty=False):
    return (isinstance(value, str) and (empty or bool(value)) and len(value.encode()) <= maximum
            and not any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in value))


def integer(value):
    return type(value) is int and 0 <= value <= 2**63 - 1


def profile(value):
    require(isinstance(value, str), "Invalid OMP profile.")
    if value in ("", "default"):
        return ""
    require(re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", value) and not value.endswith(".")
            and not re.match(r"^(con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)", value), "Invalid OMP profile.")
    return value


def identity(value):
    require(isinstance(value, dict) and re.fullmatch(r"\$[0-9]+", value.get("id", ""))
            and all(integer(value.get(k)) and value[k] > 0 for k in ("server_pid", "server_start", "created"))
            and text(value.get("socket_path")) and os.path.isabs(value["socket_path"]), "Invalid tmux lifetime identity.")
    return value


def omp(value):
    require(isinstance(value, dict) and text(value.get("session_id"), 256)
            and all(text(value.get(k)) and os.path.isabs(value[k]) for k in ("session_file", "cwd")), "Invalid OMP identity.")
    profile(value.get("profile"))
    return value


def checksummed_layout(body):
    checksum = 0
    for byte in body.encode():
        checksum = (((checksum >> 1) | ((checksum & 1) << 15)) + byte) & 0xffff
    return '%04x,%s' % (checksum, body)


def normalized_layout(value):
    """tmux emits legacy layouts or V2 JSON; store one portable layout representation."""
    require(text(value, 32768), "Invalid window layout.")
    if not value.startswith('{'):
        return value
    document = json.loads(value)
    require(isinstance(document, dict) and document.get('V') == 2, "Unsupported tmux layout version.")
    nodes = 0

    def cell(node, depth=0):
        nonlocal nodes
        nodes += 1
        require(depth <= MAX_PANES and nodes <= MAX_PANES * 2, "Layout nesting limit exceeded.")
        require(isinstance(node, dict), "Invalid JSON layout cell.")
        dimensions = [node.get(k) for k in ('w', 'h', 'x', 'y')]
        require(all(integer(n) and n <= 10000 for n in dimensions), "Invalid JSON layout dimensions.")
        width, height, x, y = dimensions
        require(width > 0 and height > 0, "Empty JSON layout cell.")
        prefix = '%dx%d,%d,%d' % (width, height, x, y)
        if node.get('t') == 'p':
            pane = node.get('I')
            require(isinstance(pane, str) and re.fullmatch(r'%[0-9]+', pane), "Invalid JSON layout pane.")
            return prefix + ',' + pane[1:]
        require(node.get('t') in ('h', 'v'), "Invalid JSON layout split.")
        children = node.get('c')
        require(isinstance(children, list) and 2 <= len(children) <= MAX_PANES, "Invalid JSON layout children.")
        opener, closer = ('{', '}') if node['t'] == 'h' else ('[', ']')
        return prefix + opener + ','.join(cell(child, depth + 1) for child in children) + closer

    return checksummed_layout(cell(document.get('L')))


def layout(value, panes):
    """Parse tmux's layout tree, rejecting duplicate/missing leaves and impossible bounds."""
    require(text(value, 32768) and re.fullmatch(r"[0-9a-f]{4},[0-9x,{}\[\]]+", value), "Invalid window layout.")
    body = value[5:]
    position = 0
    leaves = []

    def cell(depth=0):
        nonlocal position
        require(depth <= MAX_PANES, "Layout nesting limit exceeded.")
        match = re.match(r"([0-9]+)x([0-9]+),([0-9]+),([0-9]+)", body[position:])
        require(match is not None, "Invalid layout cell.")
        width, height, x, y = map(int, match.groups())
        require(0 < width <= 10000 and 0 < height <= 10000 and x <= 10000 and y <= 10000, "Invalid layout dimensions.")
        position += match.end()
        require(position < len(body), "Incomplete layout.")
        if body[position] == ',':
            position += 1
            leaf = re.match(r"[0-9]+", body[position:])
            require(leaf is not None, "Invalid layout pane.")
            leaves.append('%' + leaf[0])
            position += leaf.end()
        else:
            opener = body[position]
            require(opener in '{[', "Invalid layout split.")
            closer = '}' if opener == '{' else ']'
            position += 1
            count = 0
            while True:
                cell(depth + 1)
                count += 1
                require(position < len(body), "Incomplete layout split.")
                delimiter = body[position]
                position += 1
                if delimiter == closer:
                    break
                require(delimiter == ',', "Invalid layout separator.")
            require(count >= 2, "Empty layout split.")
        return width, height

    dimensions = cell()
    require(position == len(body) and len(leaves) == len(set(leaves)) and set(leaves) == set(panes), "Layout does not match its panes.")
    return dimensions


def validate_record(value):
    require(isinstance(value, dict) and isinstance(value.get("id"), str) and HEX.fullmatch(value['id']), "Invalid workspace id.")
    identity(value.get('session'))
    require(text(value.get('name'), 256) and not any(c in value['name'] for c in ':.'), "Invalid session name.")
    require(integer(value.get('updated')), "Invalid workspace timestamp.")
    lineage = value.get('lineage')
    if lineage is not None:
        require(isinstance(lineage, dict) and integer(lineage.get('restored_at')), "Invalid workspace lineage.")
        identity(lineage.get('previous'))
    windows = value.get('windows')
    require(isinstance(windows, list) and 0 < len(windows) <= MAX_WINDOWS, "Invalid workspace windows.")
    pane_ids = []
    for window in windows:
        require(isinstance(window, dict) and text(window.get('name'), 256) and type(window.get('active')) is bool, "Invalid window metadata.")
        panes = window.get('panes')
        require(isinstance(panes, list) and 0 < len(panes) <= MAX_PANES, "Invalid window panes.")
        for pane in panes:
            require(isinstance(pane, dict) and re.fullmatch(r'%[0-9]+', pane.get('id', ''))
                    and text(pane.get('directory')) and os.path.isabs(pane['directory']) and type(pane.get('active')) is bool, "Invalid pane metadata.")
            if pane.get('omp') is not None:
                omp(pane['omp'])
            pane_ids.append(pane['id'])
        require(sum(p['active'] for p in panes) == 1, "Invalid active pane.")
        layout(window.get('layout'), [p['id'] for p in panes])
    require(len(pane_ids) <= MAX_PANES and len(set(pane_ids)) == len(pane_ids)
            and sum(w['active'] for w in windows) == 1, "Invalid workspace structure.")
    return value


def digest(value):
    return hashlib.sha256(json.dumps(value, separators=(',', ':'), ensure_ascii=True).encode()).hexdigest()


def runtime_id(session):
    return digest([session[k] for k in ('socket_path', 'server_pid', 'server_start', 'id', 'created')])


def root_path():
    home = os.environ.get('HOME', '')
    require(os.path.isabs(home), "HOME must be absolute.")
    root = os.environ.get('XDG_STATE_HOME', '')
    if not os.path.isabs(root):
        root = os.path.join(home, '.local', 'state')
    return os.path.join(root, 'delux', 'workspaces')


def directory(path, create=True):
    """Traverse without symlinks; operate relative to descriptors, not checked paths."""
    require(text(path) and os.path.isabs(path), "Invalid storage path.")
    fd = os.open('/', os.O_RDONLY | os.O_DIRECTORY)
    try:
        for part in path.split('/')[1:]:
            require(part not in ('', '.', '..'), "Invalid storage path component.")
            try:
                child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            except FileNotFoundError:
                if not create:
                    raise
                os.mkdir(part, 0o700, dir_fd=fd)
                os.fsync(fd)
                child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            os.close(fd)
            fd = child
        require(os.fstat(fd).st_uid == os.getuid(), "Storage directory belongs to another account.")
        return fd
    except BaseException:
        os.close(fd)
        raise


def read_file(fd, name, missing=None):
    try:
        source = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    except FileNotFoundError:
        return missing
    with os.fdopen(source, 'rb') as stream:
        info = os.fstat(stream.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and info.st_nlink == 1, "Unsafe file ownership or type.")
        data = stream.read(LIMIT + 1)
    require(len(data) <= LIMIT, "Workspace file exceeds size limit.")
    return data


def atomic(fd, name, data, expected=(), no_clobber=False):
    require('/' not in name and name not in ('.', '..'), "Invalid storage filename.")
    current = read_file(fd, name)
    require(not expected or current == expected[0], "Installation target changed concurrently.")
    temporary = '.tmp-' + os.urandom(12).hex()
    try:
        target = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=fd)
        with os.fdopen(target, 'wb') as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        require(read_file(fd, name) == current, "Workspace file changed concurrently.")
        if no_clobber and current is None:
            os.link(temporary, name, src_dir_fd=fd, dst_dir_fd=fd, follow_symlinks=False)
            os.unlink(temporary, dir_fd=fd)
        else:
            os.replace(temporary, name, src_dir_fd=fd, dst_dir_fd=fd)
        os.fsync(fd)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temporary, dir_fd=fd)


def encoded(value):
    data = json.dumps(value, ensure_ascii=True, separators=(',', ':')).encode()
    require(len(data) <= LIMIT, "Workspace metadata exceeds size limit.")
    return data


class Store:
    def __init__(self, read_only=False):
        self.read_only = read_only

    def __enter__(self):
        self.fds = []
        try:
            try:
                self.root = directory(root_path(), create=not self.read_only)
            except FileNotFoundError:
                if self.read_only:
                    return None
                raise
            self.fds.append(self.root)
            if not self.read_only:
                os.fchmod(self.root, 0o700)
            flags = os.O_RDONLY if self.read_only else os.O_RDWR | os.O_CREAT
            self.lock = os.open('.lock', flags | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600, dir_fd=self.root)
            self.fds.append(self.lock)
            info = os.fstat(self.lock)
            require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and info.st_nlink == 1, "Unsafe workspace lock.")
            if not self.read_only:
                os.fchmod(self.lock, 0o600)
            try:
                mode = fcntl.LOCK_SH if self.read_only else fcntl.LOCK_EX
                fcntl.flock(self.lock, mode | fcntl.LOCK_NB)
            except BlockingIOError:
                raise WorkspaceError("Another workspace operation is active; rescan before retrying.")
            for name in ('records', 'omp', 'tombstones'):
                if not self.read_only:
                    try:
                        os.mkdir(name, 0o700, dir_fd=self.root)
                        os.fsync(self.root)
                    except FileExistsError:
                        pass
                fd = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=self.root)
                self.fds.append(fd)
                require(os.fstat(fd).st_uid == os.getuid(), "Unsafe workspace directory ownership.")
                if not self.read_only:
                    os.fchmod(fd, 0o700)
                setattr(self, name, fd)
            return self
        except BaseException:
            self.__exit__(None, None, None)
            raise

    def __exit__(self, *args):
        for fd in reversed(self.fds):
            os.close(fd)

    def enabled(self):
        marker = read_file(self.root, 'enabled', b'0\n')
        require(marker in (b'0\n', b'1\n'), "Malformed recording marker.")
        return marker == b'1\n'

    def files(self, fd):
        with os.scandir(fd) as entries:
            for count, entry in enumerate(entries, 1):
                require(count <= MAX_RECORDS * MAX_PANES, "Workspace store exceeds file limit.")
                name = entry.name
                if name.startswith('.tmp-'):
                    continue
                require(name.endswith('.json') and HEX.fullmatch(name[:-5]), "Invalid workspace store filename.")
                yield name

    def load(self):
        records = {}
        total = 0
        for name in self.files(self.records):
            data = read_file(self.records, name)
            total += len(data)
            require(total <= LIMIT, "Saved workspace metadata exceeds total size limit.")
            record = validate_record(json.loads(data))
            require(record['id'] == name[:-5], "Workspace filename mismatch.")
            if read_file(self.tombstones, record['id']) is None:
                records[record['id']] = record
        require(len(records) <= MAX_RECORDS, "Too many saved workspaces.")
        return records

    def pending_restarts(self):
        result = []
        total = 0
        with os.scandir(self.root) as entries:
            for count, entry in enumerate(entries, 1):
                require(count <= MAX_RECORDS * MAX_PANES, "Workspace store exceeds file limit.")
                if not entry.name.startswith('restart-'):
                    continue
                key = entry.name[len('restart-'):]
                require(HEX.fullmatch(key), "Invalid restart marker filename.")
                data = read_file(self.root, entry.name)
                require(data is not None, "Restart marker disappeared during inspection.")
                total += len(data)
                require(total <= LIMIT and len(result) < MAX_RECORDS, "Too many pending restart markers.")
                value = json.loads(data)
                require(isinstance(value, dict) and integer(value.get('started')), "Invalid restart marker.")
                identity(value.get('session'))
                result.append(key)
        return sorted(result)

    def sidecars(self):
        result = []
        total = 0
        for name in self.files(self.omp):
            data = read_file(self.omp, name)
            total += len(data)
            require(total <= LIMIT, "OMP identity metadata exceeds total size limit.")
            value = json.loads(data)
            require(isinstance(value, dict) and value.get('version') == 1 and integer(value.get('updated'))
                    and re.fullmatch(r'%[0-9]+', value.get('pane_id', '')), "Malformed OMP sidecar.")
            identity(value.get('session'))
            omp(value.get('omp'))
            require('process' in value, "OMP sidecar lacks process-lifetime information.")
            if value['process'] is not None:
                process = value['process']
                require(isinstance(process, dict) and integer(process.get('pid')) and process['pid'] > 0
                        and process.get('uid') == os.getuid() and text(process.get('started'), 128),
                        "Invalid OMP process lifetime.")
            require(name[:-5] == digest([runtime_id(value['session']), value['pane_id']]), "OMP sidecar filename mismatch.")
            result.append(value)
        return result

    def save(self, record):
        validate_record(record)
        if read_file(self.tombstones, record['id']) is None:
            if record.get('lineage') is None:
                data = read_file(self.records, record['id'] + '.json')
                if data is not None:
                    previous = validate_record(json.loads(data))
                    require(previous['id'] == record['id'], "Workspace filename mismatch.")
                    if previous['session'] == record['session'] and previous.get('lineage') is not None:
                        record = dict(record, lineage=previous['lineage'])
            atomic(self.records, record['id'] + '.json', encoded(record))

    def save_sidecar(self, value):
        key = digest([runtime_id(value['session']), value['pane_id']])
        previous = [item for item in self.sidecars()
                    if digest([runtime_id(item['session']), item['pane_id']]) != key]
        encoded(previous + [value])
        atomic(self.omp, key + '.json', encoded(value))


def recording_enabled():
    try:
        fd = directory(root_path(), False)
    except FileNotFoundError:
        return False
    try:
        marker = read_file(fd, 'enabled', b'0\n')
        require(marker in (b'0\n', b'1\n'), "Malformed recording marker.")
        return marker == b'1\n'
    finally:
        os.close(fd)


def run(args, cwd=None, diagnostic_locale=True):
    timeout = min(4, DEADLINE - time.monotonic()) if DEADLINE else 4
    require(timeout > 0, "Workspace operation timed out; rescan before retrying.")
    environment = os.environ.copy()
    if diagnostic_locale:
        environment['LC_ALL'] = 'C'
    with subprocess.Popen(args, cwd=cwd, env=environment, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as child:
        data = bytearray()
        selector = selectors.DefaultSelector()
        try:
            selector.register(child.stdout, selectors.EVENT_READ)
            end = time.monotonic() + timeout
            while True:
                remaining = end - time.monotonic()
                require(remaining > 0, "tmux command timed out; rescan before retrying.")
                ready = selector.select(remaining)
                require(ready, "tmux command timed out; rescan before retrying.")
                chunk = os.read(child.stdout.fileno(), 65536)
                if not chunk:
                    break
                data.extend(chunk)
                require(len(data) <= LIMIT, "tmux output exceeds limit.")
            child.wait(timeout=max(.01, end - time.monotonic()))
        except BaseException:
            child.kill()
            child.wait()
            raise
        finally:
            selector.close()
    return child.returncode, data.decode('utf-8')


class Tmux:
    def __init__(self, socket=None):
        self.prefix = ['tmux', '-N', '-u'] + (['-S', socket] if socket else ['-L', 'default'])

    def call(self, *args, absent=False):
        # tmux parses a trailing semicolon even in an already-separated argv.
        escaped = [arg[:-1] + r'\;' if arg.endswith(';') else arg for arg in args]
        prefix = [arg for arg in self.prefix if arg != '-N'] if args[0] == 'new-session' else self.prefix
        # A new tmux server inherits this client's environment for future panes.
        code, output = run(prefix + escaped, diagnostic_locale=args[0] != 'new-session')
        if code:
            if absent and code == 1 and re.fullmatch(r'(?:no server running on [^\n]+|error connecting to [^\n]+ \(No such file or directory\))\n?', output):
                return None
            raise WorkspaceError('tmux operation failed: ' + output[:1000].strip())
        return output.removesuffix('\n')

    def field(self, target, key):
        result = self.call('display-message', '-p', '-t', target, '#{' + key + '}')
        require(text(result, 32768, True), "tmux returned unsafe metadata.")
        return result

    def sessions(self):
        rows = self.call('list-sessions', '-F', '#{session_id} #{pid} #{start_time} #{session_created}', absent=True)
        if rows is None:
            return []
        require(rows and len(rows.splitlines()) <= MAX_RECORDS, "Invalid session inventory.")
        result = []
        socket = None
        for row in rows.splitlines():
            require(re.fullmatch(r'\$[0-9]+ [0-9]+ [0-9]+ [0-9]+', row), "Malformed tmux inventory.")
            sid, pid, start, created = row.split()
            if socket is None:
                socket = self.field(sid + ':', 'socket_path')
            result.append(identity({'id': sid, 'server_pid': int(pid), 'server_start': int(start),
                                    'created': int(created), 'socket_path': socket}))
        return result

    def assert_live(self, session):
        require(session in self.sessions(), "tmux session lifetime changed; rescan before retrying.")

    def capture(self, session):
        self.assert_live(session)
        target = session['id'] + ':'
        owned = self.field(target, '@delux_workspace_id')
        require(not owned or HEX.fullmatch(owned), "Malformed tmux workspace identity.")
        record = {'id': owned or runtime_id(session), 'session': session, 'name': self.field(target, 'session_name'),
                  'windows': [], 'updated': int(time.time())}
        rows = self.call('list-windows', '-t', session['id'], '-F', '#{window_id} #{window_active}')
        require(rows and len(rows.splitlines()) <= MAX_WINDOWS, "Invalid window inventory.")
        for row in rows.splitlines():
            require(re.fullmatch(r'@[0-9]+ [01]', row), "Malformed window inventory.")
            wid, active = row.split()
            window = {'name': self.field(wid, 'window_name'), 'layout': normalized_layout(self.field(wid, 'window_layout')),
                      'active': active == '1', 'panes': []}
            pane_rows = self.call('list-panes', '-t', wid, '-F', '#{pane_id} #{pane_active}')
            require(pane_rows and len(pane_rows.splitlines()) <= MAX_PANES, "Invalid pane inventory.")
            for pane_row in pane_rows.splitlines():
                require(re.fullmatch(r'%[0-9]+ [01]', pane_row), "Malformed pane inventory.")
                pid, pane_active = pane_row.split()
                # A retained failed pane has no process cwd; tmux still knows its launch directory.
                window['panes'].append({'id': pid, 'directory': self.field(pid, '?pane_dead,#{pane_start_path},#{pane_current_path}'),
                                        'active': pane_active == '1', 'omp': None})
            # Layout/pane races must not replace a complete saved record.
            require(window['layout'] == normalized_layout(self.field(wid, 'window_layout')), "Window changed during capture.")
            record['windows'].append(window)
        self.assert_live(session)
        return validate_record(record)

    def guarded(self, session, args):
        def escape(value):
            return str(value).replace('#', '##').replace(',', '#,').replace('}', '#}')
        conditions = ['#{==:#{' + key + '},' + escape(session[field]) + '}' for key, field in
                      [('session_id', 'id'), ('pid', 'server_pid'), ('start_time', 'server_start'), ('socket_path', 'socket_path')]]
        condition = conditions[0]
        for item in conditions[1:]:
            condition = '#{&&:' + condition + ',' + item + '}'
        output = self.call('if-shell', '-F', '-t', session['id'] + ':', condition,
                           shlex.join(args), 'display-message -p DELUX_WORKSPACE_CHANGED')
        require(output != 'DELUX_WORKSPACE_CHANGED', "tmux session lifetime changed during restore.")
        return output


def merge(record, sidecars, previous=None):
    if previous and previous['id'] == record['id'] and previous['session'] == record['session']:
        if record.get('lineage') is None and previous.get('lineage') is not None:
            record['lineage'] = previous['lineage']
    for window in record['windows']:
        for pane in window['panes']:
            matches = [s for s in sidecars if s['session'] == record['session'] and s['pane_id'] == pane['id']]
            if matches:
                pane['omp'] = max(matches, key=lambda s: s['updated'])['omp']
            elif previous and previous['session'] == record['session']:
                old = next((p for w in previous['windows'] for p in w['panes'] if p['id'] == pane['id']), None)
                if old:
                    pane['omp'] = old.get('omp')
    return record


def prune_sidecars(store, sidecars, live, records):
    # Records must already preserve an identity before its dead process guard
    # can be removed. A surviving detached OMP process still blocks duplication.
    keys = ('session_id', 'session_file', 'profile', 'cwd')
    saved = {tuple(pane['omp'][key] for key in keys)
             for record in records for window in record['windows'] for pane in window['panes'] if pane.get('omp')}
    retained = []
    for sidecar in sidecars:
        process = sidecar.get('process')
        if (sidecar['session'] not in live and tuple(sidecar['omp'][key] for key in keys) in saved
                and (process is None or process_identity(process['pid']) != process)):
            os.unlink(digest([runtime_id(sidecar['session']), sidecar['pane_id']]) + '.json', dir_fd=store.omp)
        else:
            retained.append(sidecar)
    if len(retained) != len(sidecars):
        os.fsync(store.omp)
    return retained


def snapshot(store, tmux=None, capture=False):
    records = store.load()
    sidecars = store.sidecars()
    target_live = tmux.sessions() if tmux is not None else []
    live = list(target_live)
    checked_sockets = {session['socket_path'] for session in target_live}
    saved_sockets = {record['session']['socket_path'] for record in records.values()}
    for socket in sorted(saved_sockets - checked_sockets):
        sessions = Tmux(socket).sessions()
        require(all(session['socket_path'] == socket for session in sessions),
                "tmux inventory returned a different socket; liveness is unknown.")
        live.extend(sessions)
        require(len(live) <= MAX_RECORDS, "Scoped tmux inventory exceeds session limit.")
    pending = {}
    if capture:
        for session in target_live:
            record = tmux.capture(session)
            interrupted = read_file(store.root, 'restart-' + record['id']) is not None
            if read_file(store.tombstones, record['id']) is None and not interrupted:
                pending[record['id']] = merge(record, sidecars, records.get(record['id']))
        require(target_live == tmux.sessions(), "tmux inventory changed during capture.")
    for key, record in records.items():
        if key not in pending:
            pending[key] = merge(record, sidecars)
    require(len(pending) <= MAX_RECORDS, "Too many saved workspaces.")
    result = {'records': sorted(pending.values(), key=lambda r: r['id']), 'live': live,
              'recording': store.enabled(), 'pending_restarts': store.pending_restarts()}
    encoded(result)
    if capture:
        for record in result['records']:
            store.save(record)
        prune_sidecars(store, sidecars, live, result['records'])
    return result


def verify_session(value):
    omp(value)
    require(os.path.isdir(value['cwd']), "OMP working directory no longer exists.")
    parent, name = os.path.split(value['session_file'])
    fd = directory(parent, False)
    try:
        source = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
        with os.fdopen(source, 'rb') as stream:
            info = os.fstat(stream.fileno())
            require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and info.st_nlink == 1, "Unsafe OMP session file.")
            # OMP writes an optional title slot before the session header.
            # Read at most two bounded lines, never search conversation entries.
            for index in range(2):
                line = stream.readline(65537)
                require(len(line) <= 65536 and line.endswith(b'\n'), "OMP session header is not persisted.")
                header = json.loads(line)
                if index or not isinstance(header, dict) or header.get('type') != 'title':
                    break
        require(isinstance(header, dict) and header.get('type') == 'session' and header.get('id') == value['session_id'], "OMP session file identity changed.")
    finally:
        os.close(fd)


def process_identity(pid):
    require(integer(pid) and 0 < pid < 2**31, "Invalid recorder process id.")
    code, output = run(['ps', '-p', str(pid), '-o', 'uid=,lstart=,stat='])
    if code == 1 and not output.strip():
        return None
    require(code == 0 and len(output.splitlines()) == 1, "Cannot verify recorder process lifetime.")
    fields = output.strip().split()
    require(len(fields) == 7 and fields[0].isdigit() and int(fields[0]) == os.getuid(),
            "Recorder process belongs to another account or has unknown lifetime.")
    if fields[-1].startswith('Z'):
        return None
    return {'pid': pid, 'uid': os.getuid(), 'started': ' '.join(fields[1:-1])}


def record_event(request):
    if not recording_enabled():
        return {'recorded': False, 'detail': 'Workspace recording is disabled.'}
    require(re.fullmatch(r'%[0-9]+', request.get('pane_id', '')), "Invalid recorder pane id.")
    tmux_env = request.get('tmux', '')
    require(text(tmux_env), "Recorder requires a tmux lifetime identity.")
    parts = tmux_env.rsplit(',', 2)
    require(len(parts) == 3 and os.path.isabs(parts[0]) and parts[1].isdigit() and parts[2].isdigit(), "Invalid TMUX identity.")
    value = omp(request['omp']) if request.get('omp') is not None else None
    with Store() as store:
        if not store.enabled():
            return {'recorded': False, 'detail': 'Workspace recording is disabled.'}
        if value is not None:
            try:
                verify_session(value)
            except (WorkspaceError, FileNotFoundError, ValueError):
                value = None
        process = process_identity(request.get('process_pid')) if value is not None else None
        if value is not None and process is None:
            value = None
        tmux = Tmux(parts[0])
        sessions = tmux.sessions()
        require(sessions and all(s['server_pid'] == int(parts[1]) for s in sessions), "Recorder tmux server changed.")
        sid = tmux.field(request['pane_id'], 'session_id')
        session = next((s for s in sessions if s['id'] == sid), None)
        require(session is not None, "Recorder session disappeared.")
        require(session in Tmux().sessions(), "Workspace recording supports the default tmux socket only.")
        record = tmux.capture(session)
        matches = [p for w in record['windows'] for p in w['panes'] if p['id'] == request['pane_id']]
        require(len(matches) == 1, "Recorder pane changed during capture.")
        if read_file(store.tombstones, record['id']) is not None:
            return {'recorded': False, 'detail': 'Workspace was explicitly forgotten.'}
        require(read_file(store.root, 'restart-' + record['id']) is None,
                "A workspace restore was interrupted; inspect it before recording further changes.")
        records = store.load()
        sidecars = prune_sidecars(store, store.sidecars(), sessions, records.values())
        record = merge(record, sidecars, records.get(record['id']))
        matches[0]['omp'] = value
        encoded([saved for key, saved in records.items() if key != record['id']] + [record])
        # Move an exact conversation between panes rather than retaining two owners.
        if value is not None:
            for saved in records.values():
                for window in saved['windows']:
                    for pane in window['panes']:
                        if pane.get('omp') and pane['omp']['session_id'] == value['session_id']:
                            pane['omp'] = None
                store.save(saved)
        for sidecar in sidecars:
            same_pane = sidecar['session'] == session and sidecar['pane_id'] == request['pane_id']
            same_conversation = value is not None and sidecar['omp']['session_id'] == value['session_id']
            if same_pane or same_conversation:
                os.unlink(digest([runtime_id(sidecar['session']), sidecar['pane_id']]) + '.json', dir_fd=store.omp)
        os.fsync(store.omp)
        if value is not None:
            for window in record['windows']:
                for pane in window['panes']:
                    if pane is not matches[0] and pane.get('omp') and pane['omp']['session_id'] == value['session_id']:
                        pane['omp'] = None
        require(record['id'] in records or len(records) < MAX_RECORDS, "Too many saved workspaces.")
        store.save(record)
        if value is not None:
            sidecar = {'version': 1, 'session': session, 'pane_id': request['pane_id'], 'omp': value,
                       'process': process, 'updated': int(time.time())}
            store.save_sidecar(sidecar)
        detail = 'Workspace captured.' if value else 'Workspace captured; this pane has no validated persisted OMP conversation.'
        return {'recorded': True, 'detail': detail}


def remap_layout(value, mapping):
    body = re.sub(r'(\d+x\d+,\d+,\d+,)(\d+)', lambda m: m[1] + mapping['%' + m[2]][1:], value[5:])
    return checksummed_layout(body)


def assert_conversations_idle(conversations):
    if not conversations:
        return
    code, output = run(['ps', '-ww', '-u', str(os.getuid()), '-o', 'pid=,ppid=,command='])
    require(code == 0, "Cannot verify whether OMP conversations are already running.")
    processes = {}
    for line in output.splitlines():
        fields = line.strip().split(None, 2)
        require(len(fields) == 3 and fields[0].isdigit() and fields[1].isdigit(), "Malformed process inventory.")
        processes[int(fields[0])] = (int(fields[1]), fields[2])
    ancestors = set()
    pid = os.getpid()
    while pid and pid not in ancestors:
        ancestors.add(pid)
        pid = processes.get(pid, (0, ''))[0]
    for pid, (_, command) in processes.items():
        if pid in ancestors or not any(value['session_file'] in command or value['session_id'] in command
                                       for value in conversations):
            continue
        # SSH requests also contain the saved identity. Only explicit resume
        # options are evidence of a running conversation, not nested request data.
        # Keep the raw identity match because ps does not quote paths with spaces.
        try:
            arguments = shlex.split(command)
        except ValueError:
            raise WorkspaceError("Cannot verify process arguments referencing an OMP conversation.")
        require(not any(argument.partition('=')[0] in ('--resume', '--restore', '-r')
                        for argument in arguments),
                "An exact OMP conversation appears in a running process; refusing duplicate resume.")


def restore(store, tmux, requested, chooser=None, extension=None, source=None):
    requested = validate_record(requested)
    records = store.load()
    require(requested['id'] in records and records[requested['id']] == requested, "Saved workspace changed; rescan before restarting.")
    record = records[requested['id']]
    if chooser is not None:
        pane_id = chooser.get('pane_id')
        require(isinstance(pane_id, str) and re.fullmatch(r'%[0-9]+', pane_id), "Invalid OMP chooser pane id.")
        profile(chooser.get('profile'))
        target = next((p for w in record['windows'] for p in w['panes'] if p['id'] == pane_id), None)
        require(target is not None, "OMP chooser pane is not in the saved workspace.")
        require(target.get('omp') is None, "This pane already has an exact OMP conversation; use exact resume.")
    before = snapshot(store, tmux)
    require(record['session'] not in Tmux(record['session']['socket_path']).sessions(),
            "Workspace is still running on its captured tmux socket.")
    for session in tmux.sessions():
        require(session != record['session'], "Workspace is already running.")
        require(tmux.field(session['id'] + ':', 'session_name') != record['name'], "A running session already has this name.")
        require(tmux.field(session['id'] + ':', '@delux_workspace_id') != record['id'], "This workspace already has a restored runtime.")
    wanted = [p['omp'] for w in record['windows'] for p in w['panes'] if p.get('omp')]
    ids = [o['session_id'] for o in wanted]
    require(len(ids) == len(set(ids)), "Workspace contains duplicate OMP conversations.")
    for sidecar in store.sidecars():
        require(not (sidecar['session'] in before['live'] and sidecar['omp']['session_id'] in ids), "An OMP conversation is already associated with a live pane.")
        process = sidecar['process']
        if sidecar['omp']['session_id'] in ids and process is not None:
            require(process_identity(process['pid']) != process,
                    "The recorded OMP process is still alive, even if its tmux session is gone.")
    for saved in before['records']:
        if saved['session'] in before['live']:
            require(not any(p.get('omp') and p['omp']['session_id'] in ids for w in saved['windows'] for p in w['panes']), "An OMP conversation is already running.")
    launches_omp = bool(wanted) or chooser is not None
    executable = shutil.which('omp') if launches_omp else None
    require(not launches_omp or executable, "OMP executable is unavailable; no sessions were started.")
    for value in wanted:
        verify_session(value)
    for window in record['windows']:
        for pane in window['panes']:
            require(os.path.isdir(pane['directory']), "A saved pane directory no longer exists.")
    require(os.access('/bin/sh', os.X_OK), "Safe shell is unavailable.")
    first = record['windows'][0]
    width, height = layout(first['layout'], [p['id'] for p in first['panes']])
    default_size = '%dx%d' % (width, height)
    assert_conversations_idle(wanted)
    attempt = 'restart-' + record['id']
    require(read_file(store.root, attempt) is None,
            "A previous restart outcome is uncertain. Inspect the runtime before doing anything else. Forget permanently abandons this saved record; it does not retry recovery. OMP history is retained.")
    recorder_path = None
    if chooser is not None or (wanted and extension is not None):
        recorder_path = prepare_extension(store, extension, source)
    # This durable intent precedes all tmux mutations, including server startup.
    # A killed worker therefore cannot silently replay a partially applied restore.
    atomic(store.root, attempt, encoded({'session': record['session'], 'started': int(time.time())}))
    output = tmux.call('new-session', '-d', '-P', '-F', '#{session_id} #{pid} #{start_time} #{session_created} #{pane_id} #{window_id}',
                       '-s', record['name'].replace('#', '##'), '-x', str(max(width, MAX_PANES * 2 + 2)), '-y', str(max(height, 24)),
                       '-c', first['panes'][0]['directory'].replace('#', '##'), '--', '/bin/sh')
    require(re.fullmatch(r'\$[0-9]+ [0-9]+ [0-9]+ [0-9]+ %[0-9]+ @[0-9]+', output), "Creation outcome is uncertain; inspect tmux before retrying.")
    sid, pid, start, created, first_pane, first_window = output.split()
    session = identity({'id': sid, 'server_pid': int(pid), 'server_start': int(start), 'created': int(created),
                        'socket_path': tmux.field(sid + ':', 'socket_path')})
    tmux.guarded(session, ['set-option', '-t', sid, '@delux_workspace_id', record['id']])
    tmux.guarded(session, ['set-option', '-t', sid, 'default-size', default_size])
    # Persist the new lifetime before launching OMP. A failed partial restore is
    # a live workspace, never permission to blindly replay commands on retry.
    restored_at = int(time.time())
    recovery = dict(record, session=session, updated=restored_at,
                    lineage={'previous': record['session'], 'restored_at': restored_at})
    store.save(recovery)
    mappings = []
    for index, window in enumerate(record['windows']):
        if index == 0:
            pane_id, window_id = first_pane, first_window
        else:
            result = tmux.guarded(session, ['new-window', '-d', '-P', '-F', '#{pane_id} #{window_id}', '-t', sid + ':',
                                          '-c', window['panes'][0]['directory'].replace('#', '##'), '--', '/bin/sh'])
            require(re.fullmatch(r'%[0-9]+ @[0-9]+', result), "Window creation outcome is uncertain.")
            pane_id, window_id = result.split()
        tmux.guarded(session, ['rename-window', '-t', window_id, window['name'].replace('#', '##')])
        mapping = {window['panes'][0]['id']: pane_id}
        tmux.guarded(session, ['resize-window', '-t', window_id, '-x', str(max(MAX_PANES * 2 + 2, layout(window['layout'], [p['id'] for p in window['panes']])[0])), '-y', str(max(24, layout(window['layout'], [p['id'] for p in window['panes']])[1]))])
        # Each split is inserted after the first pane; reverse creation keeps
        # tmux's pane order aligned with the saved layout's cells.
        for pane in reversed(window['panes'][1:]):
            new_pane = tmux.guarded(session, ['split-window', '-d', '-h', '-l', '1', '-P', '-F', '#{pane_id}', '-t', pane_id,
                                            '-c', pane['directory'].replace('#', '##'), '--', '/bin/sh'])
            require(re.fullmatch(r'%[0-9]+', new_pane), "Pane creation outcome is uncertain.")
            mapping[pane['id']] = new_pane
        restored_layout = remap_layout(window['layout'], mapping)
        tmux.guarded(session, ['select-layout', '-t', window_id, restored_layout])
        width, height = layout(window['layout'], list(mapping))
        tmux.guarded(session, ['resize-window', '-t', window_id, '-x', str(width), '-y', str(height)])
        tmux.guarded(session, ['select-layout', '-t', window_id, restored_layout])
        active = next(p for p in window['panes'] if p['active'])
        tmux.guarded(session, ['select-pane', '-t', mapping[active['id']]])
        # resize-window temporarily forces manual sizing; restore the inherited
        # policy so an attached client can fit the recovered layout to its viewport.
        tmux.guarded(session, ['set-option', '-w', '-u', '-t', window_id, 'window-size'])
        if window['active']:
            active_window = window_id
        mappings.append(mapping)
        if chooser is not None and chooser['pane_id'] in mapping:
            chooser_pane, chooser_window = mapping[chooser['pane_id']], window_id
    tmux.guarded(session, ['select-window', '-t', active_window])
    if chooser is not None:
        tmux.guarded(session, ['select-pane', '-t', chooser_pane])
        tmux.guarded(session, ['select-window', '-t', chooser_window])
    # All structure is in place before OMP starts. respawn uses argv (not
    # send-keys); no saved shell command or prompt is replayed.
    launched = []
    for window, mapping in zip(record['windows'], mappings):
        for pane in window['panes']:
            value = pane.get('omp')
            choose = chooser is not None and pane['id'] == chooser['pane_id']
            if value or choose:
                if value:
                    verify_session(value)
                # Retain every early exit, including a clean exit before a
                # conversation/chooser opens, rather than silently losing a pane.
                restored_pane = mapping[pane['id']]
                tmux.guarded(session, ['set-option', '-p', '-t', restored_pane, 'remain-on-exit', 'on'])
                cwd = value['cwd'] if value else pane['directory']
                selected = value['profile'] if value else chooser['profile']
                args = ['respawn-pane', '-k', '-t', restored_pane, '-c', cwd.replace('#', '##'), '--', executable,
                        '--profile', profile(selected) or 'default', '--resume']
                if value:
                    args.append(value['session_file'])
                if recorder_path is not None:
                    args += ['--extension', recorder_path]
                tmux.guarded(session, args)
                launched.append(restored_pane)
                if value:
                    # Keep exact identity even when startup fails before a PID
                    # can be observed. The recorder supplies chooser identity.
                    pid = tmux.field(restored_pane, '?pane_dead,dead,#{pane_pid}')
                    process = None if pid == 'dead' else process_identity(int(pid))
                    sidecar = {'version': 1, 'session': session, 'pane_id': restored_pane, 'omp': value,
                               'process': process, 'updated': int(time.time())}
                    store.save_sidecar(sidecar)
    captured = tmux.capture(session)
    require(captured['id'] == record['id'], "Restored workspace claim changed.")
    store.save(merge(captured, store.sidecars(), recovery))
    if launched:
        # respawn-pane acknowledges spawning, not successful startup. Observe
        # early exits before dropping the uncertainty guard or auto-attaching.
        deadline = time.monotonic() + 0.25
        while True:
            rows = tmux.guarded(session, ['list-panes', '-s', '-t', sid, '-F', '#{pane_id} #{pane_dead}'])
            states = dict(row.split() for row in rows.splitlines())
            for pane_id in launched:
                require(states.get(pane_id) == '0',
                        "OMP exited during startup in pane " + pane_id
                        + ". Inspect the retained pane output and fix its launch error; the partial workspace and restart guard were preserved. No successful resume is claimed.")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(0.05, remaining))
        for pane_id in launched:
            tmux.guarded(session, ['set-option', '-p', '-t', pane_id, 'remain-on-exit', 'failed'])
    os.unlink(attempt, dir_fd=store.root)
    os.fsync(store.root)
    return session


def bundled_extension(extension, source):
    require(isinstance(source, str), "Bundled worker source is unavailable.")
    require(isinstance(extension, str) and extension.startswith(MARKER + '\n') and extension.count(SENTINEL) == 1, "Invalid bundled recorder extension.")
    data = extension.replace(SENTINEL, json.dumps(source)).encode()
    require(len(data) <= LIMIT, "Bundled recorder exceeds size limit.")
    return data


def prepare_extension(store, extension, source):
    data = bundled_extension(extension, source)
    name = 'recorder.ts'
    existing = read_file(store.root, name)
    require(existing is None or existing.startswith((MARKER + '\n').encode()), "Refusing to replace an unowned workspace extension.")
    atomic(store.root, name, data, expected=(existing,), no_clobber=True)
    return os.path.join(root_path(), name)


def install_extension(profile_value, extension, source):
    selected = profile(profile_value)
    data = bundled_extension(extension, source)
    home = os.environ.get('HOME', '')
    require(os.path.isabs(home), "HOME must be absolute.")
    root = os.path.normpath(os.path.join(home, (os.environ.get('PI_CONFIG_DIR') or '.omp').lstrip('/')))
    override = os.environ.get('PI_CODING_AGENT_DIR')
    try:
        inherited = profile(os.environ.get('PI_PROFILE', ''))
    except WorkspaceError:
        inherited = ''
    if inherited and override == os.path.join(root, 'profiles', inherited, 'agent'):
        override = None
    target = os.path.join(root, 'profiles', selected, 'agent') if selected else override or os.path.join(root, 'agent')
    if target == '~' or target.startswith('~/'):
        target = home + target[1:]
    target = os.path.abspath(target)
    target = os.path.join(target, 'extensions')
    fd = directory(target)
    name = 'delux-workspaces.ts'
    try:
        existing = read_file(fd, name)
        require(existing is None or existing.startswith((MARKER + '\n').encode()), "Refusing to replace an unowned workspace extension.")
        atomic(fd, name, data, expected=(existing,), no_clobber=True)
    finally:
        os.close(fd)
    return 'Installed ' + os.path.join(target, name) + '. Restart/resume running OMP at a safe point to load it; installation does not inject it.'


def stop(store, tmux, requested):
    requested = validate_record(requested)
    records = store.load()
    require(requested['id'] in records and records[requested['id']]['session'] == requested['session'],
            "Saved workspace lifetime changed; rescan before stopping.")
    tmux.assert_live(requested['session'])
    captured = tmux.capture(requested['session'])
    require(captured['id'] == requested['id'], "Workspace identity changed before stopping.")
    store.save(merge(captured, store.sidecars(), records[requested['id']]))
    tmux.guarded(requested['session'], ['kill-session', '-t', requested['session']['id']])
    require(requested['session'] not in tmux.sessions(), "Stop outcome is uncertain; inspect tmux before retrying.")


def execute(request, source=None):
    action = request.get('action')
    if action == 'record':
        return record_event(request)
    if action == 'inspect':
        with Store(read_only=True) as store:
            result = snapshot(store) if store is not None else {
                'records': [], 'live': [], 'recording': False, 'pending_restarts': []}
            return {'snapshot': result, 'restored': None, 'detail': ''}
    require(action in ('scan', 'disable', 'forget', 'restart', 'choose_omp', 'stop', 'install_omp', 'prepare_omp'), "Unknown workspace action.")
    with Store() as store:
        if action == 'prepare_omp':
            recorder_path = prepare_extension(store, request.get('extension'), source)
            return {'snapshot': {'records': [], 'live': [], 'pending_restarts': [], 'recording': store.enabled()},
                    'restored': None, 'recorder_path': recorder_path,
                    'detail': 'OMP workspace recorder prepared; recording preference was not changed.'}
        tmux = Tmux()
        restored = None
        detail = ''
        if action == 'scan':
            atomic(store.root, 'enabled', b'1\n')
        elif action == 'disable':
            atomic(store.root, 'enabled', b'0\n')
            detail = 'Workspace recording disabled; saved workspaces retained.'
        elif action == 'forget':
            key = request.get('id')
            require(isinstance(key, str) and HEX.fullmatch(key), "Invalid workspace id.")
            records = store.load()
            record = records.get(key)
            atomic(store.tombstones, key, b'1\n')
            with contextlib.suppress(FileNotFoundError):
                os.unlink(key + '.json', dir_fd=store.records)
            with contextlib.suppress(FileNotFoundError):
                os.unlink('restart-' + key, dir_fd=store.root)
            os.fsync(store.root)
            for sidecar in store.sidecars():
                if runtime_id(sidecar['session']) == key or (record and sidecar['session'] == record['session']):
                    os.unlink(digest([runtime_id(sidecar['session']), sidecar['pane_id']]) + '.json', dir_fd=store.omp)
            os.fsync(store.records)
            os.fsync(store.omp)
            detail = 'Workspace forgotten; running processes and conversation history were not changed.'
        elif action in ('restart', 'choose_omp'):
            chooser = {'pane_id': request.get('pane_id'), 'profile': request.get('profile')} if action == 'choose_omp' else None
            record = request.get('record')
            restored = restore(store, tmux, record, chooser, request.get('extension'), source)
            exact = sum(bool(p.get('omp')) for w in record['windows'] for p in w['panes'])
            if chooser is not None:
                detail = 'OMP history chooser opened; select the conversation to resume. No historical conversation was guessed.'
                if exact:
                    detail += ' Other recorded exact OMP conversations were resumed.'
            elif exact:
                detail = 'Recorded exact OMP conversations resumed; other panes are fresh shells.'
            else:
                detail = 'Shell-only workspace layout restored with fresh shells. No OMP conversation was resumed.'
        elif action == 'stop':
            stop(store, tmux, request.get('record'))
            detail = 'Session stopped after saving workspace metadata. Unsaved application state was not preserved.'
        else:
            require(isinstance(source, str), "Bundled worker source is unavailable.")
            detail = install_extension(request.get('profile'), request.get('extension'), source)
        return {'snapshot': snapshot(store, tmux, action == 'scan'), 'restored': restored, 'detail': detail}


def main():
    global DEADLINE
    DEADLINE = time.monotonic() + 20
    try:
        if len(sys.argv) == 3 and sys.argv[1] == 'record':
            request = json.loads(sys.argv[2])
            request['action'] = 'record'
        elif len(sys.argv) == 2:
            request = json.loads(sys.argv[1])
        elif len(sys.argv) == 1:
            raw = sys.stdin.buffer.read(LIMIT + 1)
            require(len(raw) <= LIMIT, "Workspace request exceeds size limit.")
            request = json.loads(raw)
        else:
            raise WorkspaceError('Invalid worker invocation.')
        require(isinstance(request, dict), "Invalid workspace request.")
        if request.get('action') == 'record':
            DEADLINE = time.monotonic() + 6
        source = request.pop('source', globals().get('_DELUX_SOURCE'))
        print(encoded(execute(request, source)).decode())
        return 0
    except (WorkspaceError, OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError) as error:
        print('Workspace operation failed: ' + str(error)[:1500], file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
