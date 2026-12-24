#!/usr/bin/env python3
"""Offline CLI comparison on macOS/Linux. Run with python3 benchmarks/run.py."""
import argparse
import json
import math
import os
import platform
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from statistics import median
from time import perf_counter_ns


APPS = ('novi', 'freehand')
CASES = {
    'help': '启动 --help', 'single': '单轮回复 OK', 'stream': '流式输出 2,048 段，共 32 KiB',
    **{f'bash-{n}': f'连续 {n} 次 Bash' for n in (1, 10, 50, 100)},
    **{f'read-{n}': f'读取 {n} KiB 并计数' for n in (1, 100, 1024)},
    'search': '搜索 256 个文件，约 4 MiB', 'edit-10': '连续修改文件 10 次',
    'resume': '恢复约 32 KiB 的历史', 'compact': '恢复历史并压缩一次',
}
HISTORY = 'history-marker ' + 'abcdef01' * 4096
SUMMARY = 'summary-marker'
CHUNK = '0123456789abcdef'
KEY = 'offline-benchmark-only'


def stream(delta, finish, count=1):
    def event(d, reason):
        choice = {'index': 0, 'delta': d, 'finish_reason': reason}
        return b'data: ' + json.dumps({'choices': [choice]}).encode() + b'\n\n'
    return event(delta, None) * count + event({}, finish) + b'data: [DONE]\n\n'


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        server = self.server
        now = perf_counter_ns()
        try:
            if self.path != '/v1/chat/completions' or self.headers.get('Authorization') != 'Bearer ' + KEY:
                raise ValueError('unexpected endpoint or credential')
            req = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            if not req.get('stream') or req['model'] != 'gpt-4o':
                raise ValueError('expected streaming chat request')
            i = server.calls
            server.calls += 1
            if i > 0 and server.steps:
                last = next((m for m in reversed(req['messages']) if m['role'] == 'tool'), {})
                marker = server.steps[i - 1][1]
                if last.get('tool_call_id') != f'call_{i-1}' or marker not in last['content']:
                    raise ValueError(f'missing tool result {marker!r} in {str(last)[:200]}')
                server.intervals.append((now - server.sent) / 1e6)
            if server.history:
                marker = server.history[i]
                if marker not in json.dumps(req['messages']):
                    raise ValueError(f'missing {marker} in resumed request {i}')
            body = server.responses[i]
        except (KeyError, IndexError, ValueError, TypeError) as exc:
            server.error = str(exc)
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        server.sent = perf_counter_ns()
        self.wfile.write(body)


def prepare(server, steps, answer, chunks=1, history=()):
    server.calls, server.error, server.intervals = 0, None, []
    server.steps, server.history, server.responses = steps, history, []
    for i, (command, _) in enumerate(steps):
        fn = {'name': 'bash', 'arguments': json.dumps({'command': command})}
        call = {'index': 0, 'id': f'call_{i}', 'type': 'function', 'function': fn}
        server.responses.append(stream({'tool_calls': [call]}, 'tool_calls'))
    if len(history) == 2:
        server.responses.append(stream({'content': SUMMARY}, 'stop'))
    server.responses.append(stream({'content': answer}, 'stop', chunks))


def workload(case, work):
    if case.startswith('bash-'):
        return [(f'printf bench{i:03d}', f'bench{i:03d}') for i in range(int(case[5:]))]
    if case.startswith('read-'):
        size = int(case[5:]) * 1024
        (work / 'data').write_bytes(b'x' * size)
        return [('cat data | wc -c', str(size))]
    if case == 'search':
        for i in range(256):
            (work / f'f{i:03d}').write_text('row of text...!\n' * 1024 + ('needle\n' if i == 123 else ''))
        return [('rg -n needle .', 'f123:1025:needle')]
    if case == 'edit-10':
        (work / 'file').write_text('v0\n')
        return [(f"sed 's/^v{i}$/v{i+1}/' file > temp && mv temp file && cat file", f'v{i+1}')
                for i in range(10)]
    return []


def measure(cmd, work, env, server, expected):
    # wait4 reports the peak RSS for this invocation, unlike cumulative RUSAGE_CHILDREN.
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        start = perf_counter_ns()
        with subprocess.Popen(cmd, cwd=work, env=env, start_new_session=True,
                              stdin=subprocess.DEVNULL, stdout=out, stderr=err) as proc:
            timer = threading.Timer(45, os.killpg, (proc.pid, signal.SIGKILL))
            timer.start()
            try:
                _, status, usage = os.wait4(proc.pid, 0)
                elapsed = (perf_counter_ns() - start) / 1e6
                proc.returncode = os.waitstatus_to_exitcode(status)
            finally:
                timer.cancel()
        out.seek(0)
        result = out.read().strip()
        if (proc.returncode or server.error or server.calls != len(server.responses)
                or (expected is not None and result != expected.encode())):
            err.seek(0)
            raise RuntimeError(f'{cmd[0]} exit={proc.returncode} requests={server.calls}/{len(server.responses)} '
                               f'{server.error or ""} stdout={result[:100]} stderr={err.read()[-600:]}')
    rss = usage.ru_maxrss / (1024 ** 2 if sys.platform == 'darwin' else 1024)
    row = {'ms': elapsed, 'rss_mib': rss, 'requests': server.calls}
    if server.intervals:
        row['tool_roundtrip_ms'] = server.intervals
    return row


def trial(server, app, binary, case):
    with tempfile.TemporaryDirectory() as root:
        home, work = Path(root) / 'home', Path(root) / 'work'
        home.mkdir()
        work.mkdir()
        env = {'HOME': str(home), 'TMPDIR': root, 'PATH': os.environ['PATH'], 'LANG': 'en_US.UTF-8',
               'BENCH_KEY': KEY, 'FREEHAND_HOME': str(home / '.freehand')}
        if case == 'help':
            prepare(server, [], '')
            server.responses.clear()
            return measure([binary, '--help'], work, env, server, None)
        steps = workload(case, work)
        base = f'http://127.0.0.1:{server.server_port}/v1'
        cmd = [binary, '--provider', 'openai-chat', '--model', 'gpt-4o', '--api-key-env', 'BENCH_KEY',
               '--api-base', base, '-p', 'Run the benchmark.']
        if steps and app == 'novi':
            cmd.insert(1, '--yes')
        history = ()
        if case in ('resume', 'compact'):
            config = home / ('.' + app) / 'config.json'
            config.parent.mkdir()
            opts = {'enabled': case == 'compact', 'threshold_tokens': 4096, 'keep_recent_tokens': 0}
            gateway = {'api_base': base, 'api_key_env': 'BENCH_KEY'}
            config.write_text(json.dumps({'compaction': opts, 'gateway': gateway,
                                          'provider': 'openai-chat', 'model': 'gpt-4o'}))
            prepare(server, [], HISTORY)
            measure(cmd, work, env, server, HISTORY)
            history = ('history-marker', SUMMARY) if case == 'compact' else ('history-marker',)
            cmd = [binary, '-c', '-p', 'Continue.']
        answer, chunks = (CHUNK, 2048) if case == 'stream' else ('OK', 1)
        prepare(server, steps, answer, chunks, history)
        row = measure(cmd, work, env, server, answer * chunks)
        if case == 'edit-10' and (work / 'file').read_text() != 'v10\n':
            raise RuntimeError('incorrect final file')
        return row


def report(data):
    lines = ['# Novi 与 FreeHand 离线性能对比', '', data['host'], '', ' / '.join(data['versions'].values()), '',
             f"每项每个 CLI 预热 {data['warmup']} 次，交替计时 {data['runs']} 次。耗时单位为毫秒，倍数为 FreeHand 中位耗时除以 Novi 中位耗时。", '',
             '| 场景 | Novi 中位 | FreeHand 中位 | 倍数 | Novi P95 | FreeHand P95 | Novi RSS MiB | FreeHand RSS MiB |',
             '|---|---:|---:|---:|---:|---:|---:|---:|']
    for case, trials in data['samples'].items():
        times = [sorted(r['ms'] for r in trials[a]) for a in APPS]
        n, f = map(median, times)
        p, q = [t[math.ceil(.95 * len(t)) - 1] for t in times]
        x, y = [median(r['rss_mib'] for r in trials[a]) for a in APPS]
        lines.append(f'| {CASES[case]} | {n:.2f} | {f:.2f} | {f/n:.2f}× | {p:.2f} | {q:.2f} | {x:.2f} | {y:.2f} |')
    if 'bash-100' in data['samples']:
        lines.extend(['', '## 同一会话连续调用 100 次 Bash', '',
                      '从本地服务发送工具指令到收到下一次请求头，包含执行命令和构建下次请求。下表按区间汇总所有样本，排除进程启动和退出。', '',
                      '| 调用序号 | Novi 单次中位 ms | FreeHand 单次中位 ms |', '|---|---:|---:|'])
        trials = data['samples']['bash-100']
        for start, end in [(0, 10), (90, 100), (0, 100)]:
            n, f = [median(t for r in trials[a] for t in r['tool_roundtrip_ms'][start:end]) for a in APPS]
            lines.append(f'| {start+1}–{end} | {n:.2f} | {f:.2f} |')
    lines.extend(['', '## 测量范围', '',
                  '- 主表计时从启动 CLI 到退出，每次使用新的临时主目录和工作区。恢复与压缩只计第二次启动，压缩阈值为 4,096 tokens。',
                  '- 文件操作统一通过 Bash 执行。读取使用 `cat | wc -c`，搜索使用 `rg`，修改使用 `sed` 和 `mv`。',
                  '- RSS 取每次进程峰值的中位数，来源为 `wait4`，未累加并发子进程。P95 采用最近秩法。',
                  '- 本地服务返回固定的流式回复、工具指令和摘要。结果不含真实模型推理、外网延迟、编程正确率或费用。'])
    return '\n'.join(lines) + '\n'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--runs', type=int, default=20)
    parser.add_argument('--warmup', type=int, default=2)
    parser.add_argument('--case', choices=CASES, action='append')
    parser.add_argument('--out', type=Path, default=Path(__file__).parent / 'results')
    args = parser.parse_args()
    if args.runs < 1 or args.warmup < 0:
        parser.error('expected positive runs and non-negative warmup')
    cases = args.case or CASES
    bins = {a: shutil.which(a) for a in APPS}
    if not all(bins.values()) or ('search' in cases and not shutil.which('rg')):
        parser.error('install novi, freehand and ripgrep on PATH')
    with tempfile.TemporaryDirectory() as tmp:
        versions = {a: subprocess.check_output([b, '--version'], text=True, cwd=tmp,
                    env={'HOME': tmp, 'PATH': os.environ['PATH']}).strip() for a, b in bins.items()}
    data = {'host': platform.platform(), 'versions': versions, 'runs': args.runs,
            'warmup': args.warmup, 'samples': {}}
    with HTTPServer(('127.0.0.1', 0), Mock) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for case in cases:
                print(case, file=sys.stderr, flush=True)
                trials = data['samples'][case] = {a: [] for a in APPS}
                for i in range(-args.warmup, args.runs):
                    for a in (APPS if i % 2 == 0 else APPS[::-1]):
                        row = trial(server, a, bins[a], case)
                        if i >= 0:
                            trials[a].append(row)
        finally:
            server.shutdown()
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / 'samples.json').write_text(json.dumps(data, indent=2) + '\n')
    (args.out / 'report.md').write_text(report(data))
    print(report(data))


if __name__ == '__main__':
    main()
