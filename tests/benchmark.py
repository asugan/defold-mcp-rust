#!/usr/bin/env python3
"""Measure startup, memory and project analysis over stdio (Linux, uses /proc).

Usage: cargo build --release --locked && python3 tests/benchmark.py
"""
import json, os, shutil, statistics, subprocess as sp, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SERVER = os.environ.get('DEFOLD_MCP', str(ROOT / 'target/release/defold-mcp'))
FIXTURE = ROOT / 'tests/fixtures/arena'


class Server:
    def __init__(self):
        self.id = 0
        env = {k: v for k, v in os.environ.items() if k != 'DEFOLD_PROJECT_ROOT'}
        self.proc = sp.Popen([SERVER, '--log-level', 'error'], stdin=sp.PIPE, stdout=sp.PIPE,
                             stderr=sp.DEVNULL, text=True, env=env)
        self.request('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {},
                                    'clientInfo': {'name': 'benchmark', 'version': '1'}})
        print(json.dumps({'jsonrpc': '2.0', 'method': 'notifications/initialized'}),
              file=self.proc.stdin, flush=True)
        self.request('tools/list')

    def request(self, method, params=None):
        self.id += 1
        print(json.dumps({'jsonrpc': '2.0', 'id': self.id, 'method': method, 'params': params or {}}),
              file=self.proc.stdin, flush=True)
        reply = json.loads(self.proc.stdout.readline())
        assert reply.get('id') == self.id and 'result' in reply, reply
        return reply['result']

    def tool(self, name, **args):
        result = self.request('tools/call', {'name': 'defold_' + name, 'arguments': args})
        assert not result.get('isError'), result

    def rss_mib(self):
        status = Path(f'/proc/{self.proc.pid}/status').read_text().splitlines()
        return int(next(l for l in status if l.startswith('VmRSS')).split()[1]) / 1024

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=5)


def timed(fn):
    start = time.perf_counter()
    value = fn()
    return (time.perf_counter() - start) * 1000, value


def median_ms(fn, runs):
    return statistics.median(timed(fn)[0] for _ in range(runs))


rows = []
starts, memory = [], []
for _ in range(7):
    ms, server = timed(Server)
    starts.append(ms)
    memory.append(server.rss_mib())
    server.close()
rows += [('Startup + tools/list', f'{statistics.median(starts):.1f} ms'),
         ('Resident memory after start', f'{statistics.median(memory):.1f} MiB')]

server = Server()
server.tool('set_project', path=str(FIXTURE))
rows.append(('defold_project_context, fixture', f'{median_ms(lambda: server.tool("project_context"), 9):.2f} ms'))
with tempfile.TemporaryDirectory() as tmp:
    shutil.copyfile(FIXTURE / 'game.project', Path(tmp) / 'game.project')
    server.tool('set_project', path=tmp)
    obj = 'components { id: "controller" component: "/player.script" }\n'
    (Path(tmp) / 'player.script').write_text('function init(self) end\n')
    made = 0
    for count in (100, 1000):
        for i in range(made, count):
            (Path(tmp) / f'object{i}.go').write_text(obj)
        made = count
        rows.append((f'defold_validate, {count} .go files', f'{median_ms(lambda: server.tool("validate"), 5):.1f} ms'))
server.close()

width = max(len(k) for k, _ in rows)
for key, value in rows:
    print(f'{key:<{width}}  {value:>12}')
