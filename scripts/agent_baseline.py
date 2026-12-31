"""Offline comparison of reference output and catalog byte sizes."""
import json
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / 'target/release' / ('nova.exe' if os.name == 'nt' else 'nova')


def run(*args):
    return subprocess.check_output([EXE, *args], cwd=ROOT, timeout=20)


if __name__ == '__main__':
    tasks = sorted((ROOT / 'docs/llm_tasks').glob('*.nova'))
    failures = []
    for path in tasks:
        output = run('run', path).replace(b'\r\n', b'\n')
        if output != path.with_suffix('.out').read_bytes().replace(b'\r\n', b'\n'):
            failures.append(path.name)
    full = run('doc', '--json')
    compact = run('agent', 'catalog')
    print(json.dumps(dict(version=run('--version').decode().strip(),
                          reference_programs=len(tasks), mismatches=failures,
                          doc_bytes=len(full), catalog_bytes=len(compact),
                          signatures=len(json.loads(compact)['result']))))
    if failures or len(tasks) != 60:
        raise SystemExit(1)
