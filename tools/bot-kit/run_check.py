#!/usr/bin/env python3
"""Run one authorized check, retain local output, emit a small revision-linked receipt."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time

from game_cache import ROOT, safe_path, digest


def identity(root, paths):
    records = {}
    for rel in sorted(set(paths)):
        p = safe_path(root, rel)
        if not p.is_file():
            raise ValueError(f"Expected input file: {rel}")
        record = digest(p)
        records[rel] = record['sha256']
    return hashlib.sha256(json.dumps(records, sort_keys=True).encode()).hexdigest()


def command_for(argv, use_rtk):
    # Only opt in after the installed RTK's behavior has been verified.
    supported = len(argv) >= 2 and argv[0] == 'cargo' and argv[1] in ('check', 'clippy', 'test', 'build')
    if use_rtk and supported and shutil.which('rtk'):
        return ['rtk', *argv], 'rtk_filtered'
    return argv, 'native'


def run(root, cwd, argv, paths, timeout, jobs, use_rtk):
    before = identity(root, paths) if paths else None
    actual, mode = command_for(argv, use_rtk)
    folder = safe_path(root, 'artifacts/validation')
    folder.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    if jobs:
        env['CARGO_BUILD_JOBS'] = str(jobs)
    start = time.monotonic()
    with tempfile.NamedTemporaryFile(dir=folder, prefix='check-', suffix='.log', delete=False) as log:
        path = Path(log.name)
        proc = None
        state = 'finished'
        try:
            proc = subprocess.Popen(actual, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=log,
                                    stderr=subprocess.STDOUT, start_new_session=(os.name == 'posix'))
            code = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            state, code = 'timeout', 124
            if os.name == 'posix':
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            else:
                proc.kill()
            proc.wait()
        except OSError as error:
            state, code = 'launch_failed', 125
            log.write(str(error).encode('utf-8', errors='replace'))
        except KeyboardInterrupt:
            if proc is not None:
                if os.name == 'posix':
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                else:
                    proc.kill()
                proc.wait()
            state, code = 'interrupted', 130
    try:
        after = identity(root, paths) if paths else None
    except (ValueError, OSError):
        after = None
    receipt = {'command': actual, 'requested_command': argv, 'cwd': str(cwd.relative_to(root)),
               'mode': mode, 'state': state, 'exit_code': code, 'elapsed_seconds': round(time.monotonic()-start, 3),
               'timeout_seconds': timeout, 'cargo_jobs': jobs, 'input_paths': paths,
               'inputs_before': before, 'inputs_after': after, 'declared_inputs_unchanged': before is not None and before == after,
               'log': str(path.relative_to(root)), 'log_bytes': path.stat().st_size,
               'log_kind': 'native_combined' if mode == 'native' else 'filtered_not_raw'}
    receipt_path = path.with_suffix('.json')
    with receipt_path.open('x', encoding='utf-8') as out:
        json.dump(receipt, out, indent=2)
    return code, {**receipt, 'receipt': str(receipt_path.relative_to(root))}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--cwd', default='.')
    p.add_argument('--inputs', help='JSON array of all declared relevant workspace-relative input files')
    p.add_argument('--timeout', type=int, default=900)
    p.add_argument('--jobs', type=int, default=2, help='Cargo build jobs; 0 leaves environment unchanged')
    p.add_argument('--rtk-verified', action='store_true', help='Use supported RTK Cargo filter after verifying installed version')
    p.add_argument('command', nargs=argparse.REMAINDER)
    a = p.parse_args()
    cmd = a.command[1:] if a.command[:1] == ['--'] else a.command
    if not cmd or a.timeout <= 0 or a.jobs < 0:
        p.error('Need a command, positive timeout and nonnegative jobs')
    try:
        cwd = ROOT if a.cwd == '.' else safe_path(ROOT, a.cwd)
        paths = json.loads(safe_path(ROOT, a.inputs).read_text(encoding='utf-8')) if a.inputs else []
        if not isinstance(paths, list) or any(not isinstance(x, str) or not x for x in paths):
            raise ValueError('Inputs must be a JSON list of nonempty relative paths')
        code, receipt = run(ROOT, cwd, cmd, paths, a.timeout, a.jobs, a.rtk_verified)
        # Do not dump logs into model context. Full receipt stays on disk.
        print(json.dumps({k: v for k, v in receipt.items() if k != 'input_paths'}, indent=2))
        return code if code >= 0 else 128 - code
    except (OSError, ValueError) as e:
        print(f'Check helper failed: {e}', file=sys.stderr)
        return 125


if __name__ == '__main__':
    sys.exit(main())
