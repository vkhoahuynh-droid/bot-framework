#!/usr/bin/env python3
"""Rewrite the `bot-ad-closer` dependency in bot Cargo.toml files (tag, rev or local path).

Python 3.9+, stdlib only. Prints a JSON receipt; exits non-zero on error or failed validation.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

DEFAULT_GIT = 'https://github.com/vkhoahuynh-droid/bot-framework.git'
SKIP_DIRS = {'target', '.git'}
SOURCE_KEYS = ('path', 'git', 'tag', 'rev', 'branch')
DEP_RE = re.compile(r'^(?P<indent>[ \t]*)bot-ad-closer[ \t]*=[ \t]*\{(?P<body>[^}\n]*)\}(?P<tail>[^\n]*)$', re.M)
PAIR_RE = re.compile(r'([A-Za-z0-9_-]+)\s*=\s*("(?:[^"\\]|\\.)*"|\[[^\]]*\]|\{[^}]*\}|[^,]+)')
VALIDATE_CMDS = (
    ('cargo', 'check', '--all-targets'),
    ('cargo', 'clippy', '--all-targets', '--', '-D', 'warnings'),
    ('cargo', 'test', '--all-targets'),
)


def toml_str(value):
    """Return a TOML basic string literal."""
    return '"' + value.replace('\\', '\\\\').replace('"', '\\"') + '"'


def parse_body(body):
    """Parse an inline-table body into ordered (key, raw_value) pairs."""
    return [(k, v.strip()) for k, v in PAIR_RE.findall(body)]


def unquote(raw):
    if len(raw) >= 2 and raw[0] == raw[-1] == '"':
        return raw[1:-1].replace('\\"', '"').replace('\\\\', '\\')
    return raw


def render_source(spec, existing_git=None):
    """Return ordered source pairs for a spec {'tag'|'rev'|'path': value, 'git': optional}."""
    if 'path' in spec:
        return [('path', toml_str(spec['path']))]
    git = spec.get('git') or existing_git or DEFAULT_GIT
    ref = 'tag' if 'tag' in spec else 'rev'
    return [('git', toml_str(git)), (ref, toml_str(spec[ref]))]


def rewrite_text(text, spec):
    """Rewrite every inline `bot-ad-closer = { ... }` line. Returns (new_text, [(old, new)])."""
    changes = []

    def repl(m):
        pairs = parse_body(m.group('body'))
        current = {k: unquote(v) for k, v in pairs}
        extras = [(k, v) for k, v in pairs if k not in SOURCE_KEYS]
        new_pairs = render_source(spec, existing_git=current.get('git')) + extras
        body = ', '.join(f'{k} = {v}' for k, v in new_pairs)
        line = f"{m.group('indent')}bot-ad-closer = {{ {body} }}{m.group('tail')}"
        if line != m.group(0):
            changes.append((m.group(0).strip(), line.strip()))
        return line

    return DEP_RE.sub(repl, text), changes


def normalize_path(path):
    """Absolute, forward-slash path for a Cargo `path` dependency."""
    return Path(path).expanduser().resolve().as_posix()


def find_manifests(root):
    """Cargo.toml files under root declaring bot-ad-closer (skips target/, .git/, the crate itself)."""
    root = Path(root).resolve()
    found = []
    for dirpath, dirnames, filenames in os.walk(root):
        cur = Path(dirpath)
        dirnames[:] = sorted(
            d for d in dirnames
            if d not in SKIP_DIRS and not (cur.name == 'modules' and d == 'bot-ad-closer')
        )
        if 'Cargo.toml' in filenames:
            manifest = cur / 'Cargo.toml'
            if DEP_RE.search(manifest.read_text(encoding='utf-8')):
                found.append(manifest)
    return found


def run_validation(manifest_dir):
    """Run cargo check/clippy/test in manifest_dir; stop at the first failure."""
    results = []
    for cmd in VALIDATE_CMDS:
        try:
            proc = subprocess.run(cmd, cwd=str(manifest_dir), capture_output=True, text=True, check=False)
            code, tail = proc.returncode, (proc.stderr or proc.stdout).strip().splitlines()[-5:]
        except FileNotFoundError as e:
            code, tail = 127, [str(e)]
        results.append({'cmd': ' '.join(cmd), 'exit': code, **({'tail': tail} if code else {})})
        if code:
            break
    return results


def bump(manifests, spec, dry_run=False, validate=False):
    """Apply spec to manifests. Returns a receipt dict with 'ok'."""
    receipt = {'dry_run': dry_run, 'spec': spec, 'updated': [], 'unchanged': [], 'ok': True}
    for manifest in manifests:
        manifest = Path(manifest)
        text = manifest.read_text(encoding='utf-8')
        new_text, changes = rewrite_text(text, spec)
        if not changes:
            receipt['unchanged'].append(str(manifest))
            continue
        if not dry_run:
            with open(manifest, 'w', encoding='utf-8', newline='') as fh:
                fh.write(new_text)
        entry = {'manifest': str(manifest), 'changes': [{'old': o, 'new': n} for o, n in changes]}
        if validate and not dry_run:
            entry['validation'] = run_validation(manifest.parent)
            if any(r['exit'] for r in entry['validation']):
                receipt['ok'] = False
        receipt['updated'].append(entry)
    return receipt


def main(argv=None):
    parser = argparse.ArgumentParser(description='Bump the bot-ad-closer dependency in Cargo.toml files.')
    where = parser.add_mutually_exclusive_group()
    where.add_argument('--target', default='.', help='Directory to search recursively (default: .).')
    where.add_argument('--manifest', help='A single Cargo.toml to update.')
    ref = parser.add_mutually_exclusive_group(required=True)
    ref.add_argument('--tag', help='Pin to a git tag, e.g. ad-closer-v0.1.1.')
    ref.add_argument('--rev', help='Pin to a git commit SHA.')
    ref.add_argument('--path', help='Use a local checkout of modules/bot-ad-closer.')
    parser.add_argument('--git', help=f'Git URL for --tag/--rev (default: keep existing, else {DEFAULT_GIT}).')
    parser.add_argument('--dry-run', action='store_true', help='Preview changes without writing.')
    parser.add_argument('--validate', action='store_true', help='Run cargo check, clippy -D warnings and test after writing.')
    args = parser.parse_args(argv)

    if args.path and args.git:
        parser.error('--git applies only to --tag or --rev')
    if args.path:
        spec = {'path': normalize_path(args.path)}
    else:
        spec = {'tag': args.tag} if args.tag else {'rev': args.rev}
        if args.git:
            spec['git'] = args.git
    try:
        if args.manifest:
            manifest = Path(args.manifest)
            if not manifest.is_file():
                raise FileNotFoundError(f'Manifest not found: {manifest}')
            manifests = [manifest]
        else:
            if not Path(args.target).is_dir():
                raise FileNotFoundError(f'Target directory does not exist: {args.target}')
            manifests = find_manifests(args.target)
        receipt = bump(manifests, spec, dry_run=args.dry_run, validate=args.validate)
    except (OSError, ValueError) as e:
        print(json.dumps({'ok': False, 'error': str(e)}, indent=2))
        return 1
    if not manifests:
        receipt['ok'] = False
        receipt['error'] = 'no Cargo.toml declaring bot-ad-closer found'
    print(json.dumps(receipt, indent=2))
    return 0 if receipt['ok'] else 1


if __name__ == '__main__':
    sys.exit(main())
