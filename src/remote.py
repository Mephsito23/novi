"""One SSH request on a POSIX host without Novi. Run with python3 -I -B."""
import base64
import difflib
import hashlib
import json
import os
from pathlib import PurePosixPath
import re
import secrets
import select
import shutil
import signal
import stat
import subprocess
import sys
import time

MAX_FILE = 4_000_000
EXCLUDED = set('.git .novi .ssh .aws .gnupg .netrc .npmrc id_dsa id_ecdsa id_rsa id_ed25519 credentials.json'.split())
SKIP = set('target dist build node_modules vendor'.split())


def check(ok, message):
    if not ok:
        raise ValueError(message)


def shell(command, seconds):
    start = time.monotonic()
    env = {k: os.environ[k] for k in ('HOME', 'PATH', 'USER', 'LANG', 'LC_ALL', 'SHELL', 'TZ') if k in os.environ}
    process = subprocess.Popen(['bash', '--noprofile', '--norc', '-c', command], env=env,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, start_new_session=True)
    data = bytearray()
    truncated = False
    timed_out = False
    try:
        while True:
            remaining = start + seconds - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired('bash', seconds)
            ready, _, _ = select.select([sys.stdin, process.stdout], [], [], remaining)
            check(sys.stdin not in ready, 'SSH channel closed')
            if not ready:
                raise subprocess.TimeoutExpired('bash', seconds)
            chunk = os.read(process.stdout.fileno(), 65536)
            if not chunk:
                break
            room = MAX_FILE - len(data)
            truncated |= len(chunk) > room
            data.extend(chunk[:room])
        code = process.wait(timeout=max(0, start + seconds - time.monotonic()))
        status = f'[exit {code}, {time.monotonic() - start:.1f}s]'
    except subprocess.TimeoutExpired:
        timed_out = True
        code = None
        status = f'[killed after {seconds}s timeout; effects unknown]'
    finally:
        if process.returncode is None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
    text = data.decode('utf-8', 'replace').replace('\r\n', '\n').replace('\r', '\n')
    if truncated:
        text += '\n[output truncated at 4000000 bytes]'
    return [text + ('\n' if text and not text.endswith('\n') else '') + status, code, timed_out]


def allowed(name):
    n = name.lower()
    return (n not in EXCLUDED and not n.startswith('.env') and not n.endswith(('.pem', '.key'))
            and '\\' not in n and all(not (ord(c) < 32 or 127 <= ord(c) <= 159) for c in n))


def path_of(name):
    p = PurePosixPath(name)
    check(name and not p.is_absolute() and '..' not in p.parts, 'use a project-relative path without ..')
    check(all(map(allowed, p.parts)), 'excluded path: ' + name)
    return p


# Anchor every component to an open directory, including the destination of rename.
def directory(path):
    flags = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
    fd = os.open('.', flags)
    try:
        for part in path.parts:
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        return fd
    except BaseException:
        os.close(fd)
        raise


def load(parent, name):
    check(stat.S_ISREG(os.stat(name, dir_fd=parent, follow_symlinks=False).st_mode), 'expected regular file')
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    with os.fdopen(fd, 'rb') as file:
        meta = os.fstat(fd)
        check(stat.S_ISREG(meta.st_mode) and meta.st_size <= MAX_FILE, 'expected a regular file up to 4 MB')
        data = file.read(MAX_FILE + 1)
        check(len(data) <= MAX_FILE, 'oversized file')
        return data, meta.st_mode


def text(data):
    check(b'\0' not in data, 'binary file')
    return data.decode('utf-8')


def digest(data):
    return list(hashlib.sha256(data).digest())


def change(parent, path, tool, args, version, output):
    overwrite = tool == 'edit' or args.get('overwrite')
    if overwrite:
        before, mode = load(parent, path.name)
        check(digest(before) == version, 'file changed or not read yet; read it before editing')
        check(mode & 0o222, 'read-only file')
        original = text(before)
    if tool == 'write':
        content = args['content']
    else:
        content = original
        edits = args.get('edits')
        if edits is None:
            edits = [args]
        else:
            check(args.get('old') is None and args.get('new') is None, 'provide old and new or edits')
        check(1 <= len(edits) <= 100, 'provide 1–100 edits')
        crlf = '\r\n' in original and '\n' not in original.replace('\r\n', '')
        for edit in edits:
            old, new = edit['old'], edit['new']
            if crlf:
                old, new = (s.replace('\r\n', '\n').replace('\n', '\r\n') for s in (old, new))
            index = content.find(old)
            check(old and index >= 0 and content.rfind(old) == index, 'expected a unique nonempty edit match')
            content = content.replace(old, new, 1)
            check(len(content) <= MAX_FILE, 'oversized result')
    data = content.encode()
    check(len(data) <= MAX_FILE and b'\0' not in data, 'binary or oversized result')
    output['text'] = f'{path} · {len(data)} bytes'
    if overwrite:
        if len(before) + len(data) <= 500_000:
            diff = difflib.unified_diff(original.splitlines(), content.splitlines(), n=2, lineterm='')
            output['text'] += '\n' + '\n'.join(diff)
        else:
            output['text'] += ' [diff omitted for large file]'
    tmp = '.novi-' + secrets.token_hex(12)
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=parent)
    try:
        with os.fdopen(fd, 'wb') as file:
            file.write(data)
            if overwrite:
                os.fchmod(fd, mode & 0o777)
        check(not select.select([sys.stdin], [], [], 0)[0], 'SSH channel closed')
        if overwrite:
            check(load(parent, path.name)[0] == before, 'file changed during edit; read it again')
            os.replace(tmp, path.name, src_dir_fd=parent, dst_dir_fd=parent)
            tmp = None
        else:
            os.link(tmp, path.name, src_dir_fd=parent, dst_dir_fd=parent)
    finally:
        if tmp:
            os.unlink(tmp, dir_fd=parent)
    output['versions'][os.path.abspath(path)] = digest(data)


def line(number, body):
    return f'{number} | ' + (body if len(body) <= 2000 else body[:2000] + ' … [line truncated]') + '\n'


def read(args, output):
    names = args.get('files')
    if names is None:
        names = [args['path']]
    else:
        check(args.get('path') is None, 'provide path or files')
    offset, limit = args.get('offset', 1), args.get('limit', 200)
    check(1 <= len(names) <= 16 and offset > 0 and 1 <= limit <= 1000, 'invalid read range or file count')
    for name in names:
        if len(output['text']) >= 80000:
            output['text'] += '[batch truncated]\n'
            break
        try:
            path = path_of(name)
            parent = directory(path.parent)
            try:
                data, _ = load(parent, path.name)
            finally:
                os.close(parent)
            lines = text(data).splitlines()
            output['versions'][os.path.abspath(path)] = digest(data)
            output['text'] += f'{name} ({len(lines)} lines)\n'
            for i in range(offset - 1, len(lines)):
                if i >= offset - 1 + limit or len(output['text']) >= 80000:
                    output['text'] += f'[more at offset {i+1}]\n'
                    break
                output['text'] += line(i + 1, lines[i])
        except (OSError, ValueError) as error:
            output['text'] += f'{name}: {error}\n'
    check(output['versions'], output['text'])


def walk(base):
    try:
        root = directory(base)
    except NotADirectoryError:
        parent = directory(base.parent)
        try:
            check(stat.S_ISREG(os.stat(base.name, dir_fd=parent, follow_symlinks=False).st_mode), 'expected regular file')
            yield base, parent
        finally:
            os.close(parent)
        return
    try:
        for folder, dirs, files, fd in os.fwalk('.', dir_fd=root):
            dirs[:] = sorted(n for n in dirs if not n.startswith('.') and allowed(n) and n.lower() not in SKIP)
            for name in sorted(files):
                if name.startswith('.') or not allowed(name):
                    continue
                if stat.S_ISREG(os.stat(name, dir_fd=fd, follow_symlinks=False).st_mode):
                    yield base / folder / name, fd
    finally:
        os.close(root)


def search(tool, args):
    base = path_of(args.get('path', '.'))
    limit, context = args.get('limit', 100), args.get('context', 0)
    check(1 <= limit <= 1000 and context <= 50, 'invalid search limit or context')
    glob = args['pattern'] if tool == 'glob' else args.get('glob')
    check(glob is None or 0 < len(glob) <= 4096, 'invalid glob length')
    if tool == 'search':
        pattern = args['pattern']
        check(0 < len(pattern) <= 8192, 'invalid search pattern length')
        regex = re.compile(re.escape(pattern) if args.get('literal') else pattern)
    mode = args.get('mode', 'content')
    result, count = '', 0
    for path, fd in walk(base):
        relative = path.relative_to(base) if path != base else PurePosixPath(path.name)
        if glob and not (relative.match(glob) or glob.startswith('**/') and relative.match(glob[3:])):
            continue
        if tool == 'glob':
            result += str(path) + '\n'
            count += 1
        else:
            try:
                lines = text(load(fd, path.name)[0]).splitlines()
            except (OSError, ValueError):
                continue
            hits = end = 0
            for i, body in enumerate(lines):
                if not regex.search(body):
                    continue
                hits += 1
                if mode == 'count':
                    continue
                count += 1
                if hits == 1:
                    result += str(path) + '\n'
                if mode == 'files':
                    break
                if mode == 'content':
                    for j in range(max(end, i-context), min(len(lines), i+context+1)):
                        result += line(j+1, lines[j])
                    end = i+context+1
                if count >= limit or len(result) >= 80000:
                    break
            if hits and mode == 'count':
                count += 1
                result += f'{path}: {hits}\n'
        if count >= limit or len(result) >= 80000:
            return result[:80000] + '\n[result limit reached]\n'
    return result or 'No matches\n'


def verify_file(parent, path, versions):
    data, mode = load(parent, path.name)
    text(data)
    check(mode & 0o222 and digest(data) == versions.get(os.path.abspath(path)),
          'read-only file, changed or not read yet')


def verify_tree(path, versions):
    count = size = 0
    pending = [path]
    while pending:
        folder = pending.pop()
        fd = directory(folder)
        try:
            with os.scandir(fd) as entries:
                for entry in entries:
                    check(allowed(entry.name), 'excluded path')
                    child = folder / entry.name
                    meta = entry.stat(follow_symlinks=False)
                    count += 1
                    size += meta.st_size
                    check(count <= 1024 and size <= 16_000_000, 'move a smaller subtree')
                    if stat.S_ISDIR(meta.st_mode):
                        pending.append(child)
                    else:
                        verify_file(fd, child, versions)
        finally:
            os.close(fd)


def exclusive_move(parent, name, dest, target):
    # Python's os.rename replaces an existing file. Require an atomic no-replace
    # operation instead, including when the target is an empty directory.
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform == 'darwin':
        rename, flags = getattr(libc, 'renameatx_np', None), 4  # RENAME_EXCL
    elif sys.platform.startswith('linux'):
        rename, flags = getattr(libc, 'renameat2', None), 1  # RENAME_NOREPLACE
    else:
        rename = None
    check(rename is not None, 'exclusive move unavailable on this host')
    if rename(parent, os.fsencode(name), dest, os.fsencode(target), flags) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


def manage(tool, args, versions, output):
    path = path_of(args['path'])
    check(path.parts, 'expected a project path')
    parent = directory(path.parent)
    try:
        output['text'] = str(path)
        if tool != 'mkdir':
            is_dir = stat.S_ISDIR(os.stat(path.name, dir_fd=parent, follow_symlinks=False).st_mode)
            if not is_dir:
                verify_file(parent, path, versions)
            elif tool == 'move':
                verify_tree(path, versions)
        check(not select.select([sys.stdin], [], [], 0)[0], 'SSH channel closed')
        if tool == 'mkdir':
            os.mkdir(path.name, dir_fd=parent)
        elif tool == 'delete':
            (os.rmdir if is_dir else os.unlink)(path.name, dir_fd=parent)
        else:
            target = path_of(args['to'])
            check(target.parts, 'expected a project path')
            dest = directory(target.parent)
            try:
                exclusive_move(parent, path.name, dest, target.name)
            finally:
                os.close(dest)
            output['text'] += ' → ' + str(target)
            if not is_dir:
                output['versions'][os.path.abspath(target)] = versions[os.path.abspath(path)]
    finally:
        os.close(parent)


def native(job):
    signal.alarm(120)
    tool, args = next(iter(json.loads(job['request']).items()))
    args = {k: v for k, v in args.items() if v is not None}
    output = dict(text='', notes='', image=None, versions={})
    if tool == 'read':
        read(args, output)
    elif tool in ('mkdir', 'move', 'delete'):
        manage(tool, args, job['versions'], output)
    elif tool in ('edit', 'write', 'view_image'):
        path = path_of(args['path'])
        parent = directory(path.parent)
        try:
            if tool == 'view_image':
                data, _ = load(parent, path.name)
                check(len(data) <= job['image_limit'], 'image exceeds model limit')
                mime = next((kind for magic, kind in [(b'\x89PNG', 'png'), (b'\xff\xd8', 'jpeg'), (b'GIF8', 'gif'), (b'RIFF', 'webp')] if data.startswith(magic)), None)
                check(mime, 'unsupported image')
                output['image'] = 'data:image/' + mime + ';base64,' + base64.b64encode(data).decode()
                output['text'] = f'{path} · {len(data)} bytes'
            else:
                change(parent, path, tool, args, job['versions'].get(os.path.abspath(path)), output)
        finally:
            os.close(parent)
    elif tool in ('glob', 'search'):
        output['text'] = search(tool, args)
    else:
        raise ValueError(tool + ' requires remote Novi; use search or read instead')
    return output


cwd, job = json.loads(sys.stdin.buffer.readline(32_000_000))
os.chdir(os.path.expanduser(cwd) if cwd == '~' or cwd.startswith('~/') else cwd)
if job == 'Probe':
    check(sys.version_info >= (3, 8) and shutil.which('bash'), 'requires Python 3.8+ and Bash')
    print(json.dumps({'cwd': os.getcwd()}))
else:
    check(os.getcwd() == cwd, 'remote directory changed; reconnect')
    try:
        result = shell(**job['Bash']) if 'Bash' in job else native(job['Native'])
        print(json.dumps({'Ok': result}, ensure_ascii=False))
    except (OSError, ValueError, KeyError, re.error) as error:
        print(json.dumps({'Err': str(error)}))
