#!/usr/bin/env python3
"""Rewrite the `bot-ad-closer` dependency in bot Cargo.toml files (tag, rev or local path).

Handles inline entries (`bot-ad-closer = { ... }`) and dependency tables
(`[dependencies.bot-ad-closer]`) in `[dependencies]`, `[dev-dependencies]`,
`[build-dependencies]`, `[target.<cfg>.*]` and `[workspace.dependencies]`. Entries that
inherit from the workspace (`workspace = true`) are left alone. After rewriting, the
result is cross-checked with `tomllib` (Python 3.11+) so no unrewritten entry slips by.

Python 3.9+, stdlib only. Prints a JSON receipt; exits non-zero on error or failed validation.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

try:
    import tomllib
except ImportError:  # Python < 3.11: rewriting still works, the cross-check is skipped.
    tomllib = None

CRATE = 'bot-ad-closer'
DEFAULT_GIT = 'https://github.com/vkhoahuynh-droid/bot-framework.git'
SKIP_DIRS = {'target', '.git'}
SOURCE_KEYS = ('path', 'git', 'tag', 'rev', 'branch')
DEP_TABLES = ('dependencies', 'dev-dependencies', 'build-dependencies')
_KEY = r'(?:bot-ad-closer|"bot-ad-closer"|\'bot-ad-closer\')'
DEP_RE = re.compile(
    r'^(?P<indent>[ \t]*)(?P<key>' + _KEY + r')[ \t]*=[ \t]*\{(?P<body>[^}\n]*)\}(?P<tail>[^\n]*)$', re.M
)
PAIR_RE = re.compile(r'([A-Za-z0-9_-]+)\s*=\s*("(?:[^"\\]|\\.)*"|\[[^\]]*\]|\{[^}]*\}|[^,]+)')
HEADER_RE = re.compile(r'^[ \t]*\[(?!\[)(?P<name>[^\]\n]*)\][ \t]*(?:#[^\n]*)?$')
ANY_HEADER_RE = re.compile(r'^[ \t]*\[')
SEGMENT_RE = re.compile(r'[ \t]*("(?:[^"\\]|\\.)*"|\'[^\']*\'|[A-Za-z0-9_-]+)[ \t]*(\.|$)')
TABLE_SOURCE_RE = re.compile(r'^(?P<indent>[ \t]*)(?P<key>path|git|tag|rev|branch)[ \t]*=')
TABLE_WORKSPACE_RE = re.compile(r'^[ \t]*workspace[ \t]*=[ \t]*true\b')
WORKSPACE_HEADER_RE = re.compile(r'^[ \t]*\[[ \t]*workspace[ \t]*[\].]', re.M)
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
    if len(raw) >= 2 and raw[0] == raw[-1] == "'":
        return raw[1:-1]
    return raw


def render_source(spec, existing_git=None):
    """Return ordered source pairs for a spec {'tag'|'rev'|'path': value, 'git': optional}."""
    if 'path' in spec:
        return [('path', toml_str(spec['path']))]
    git = spec.get('git') or existing_git or DEFAULT_GIT
    ref = 'tag' if 'tag' in spec else 'rev'
    return [('git', toml_str(git)), (ref, toml_str(spec[ref]))]


def split_key(name):
    """Split a dotted TOML table name into unquoted segments; None if it does not parse."""
    segments, pos = [], 0
    name = name.strip()
    while pos < len(name):
        m = SEGMENT_RE.match(name, pos)
        if not m or m.end() == pos:
            return None
        segments.append(unquote(m.group(1)))
        pos = m.end()
        if not m.group(2):
            break
    return segments if pos >= len(name) else None


def is_dep_table(segments):
    """True for [dependencies], [target.X.dev-dependencies], [workspace.dependencies], etc."""
    if not segments or segments[-1] not in DEP_TABLES:
        return False
    return (len(segments) == 1
            or (len(segments) == 3 and segments[0] == 'target')
            or segments == ['workspace', 'dependencies'])


def _split_eol(line):
    stripped = line.rstrip('\r\n')
    return stripped, line[len(stripped):]


def _rewrite_inline(line, spec, changes, stats):
    content, eol = _split_eol(line)
    m = DEP_RE.match(content)
    if not m:
        return line
    pairs = parse_body(m.group('body'))
    current = {k: unquote(v) for k, v in pairs}
    if current.get('workspace') == 'true':
        stats['inherited'] += 1
        return line
    stats['source'] += 1
    extras = [(k, v) for k, v in pairs if k not in SOURCE_KEYS]
    new_pairs = render_source(spec, existing_git=current.get('git')) + extras
    body = ', '.join(f'{k} = {v}' for k, v in new_pairs)
    new = f"{m.group('indent')}{m.group('key')} = {{ {body} }}{m.group('tail')}"
    if new != content:
        changes.append((content.strip(), new.strip()))
    return new + eol


def _rewrite_table(header, body, spec, changes, stats):
    """Rewrite source keys inside a [*.dependencies.bot-ad-closer] table body."""
    if any(TABLE_WORKSPACE_RE.match(line) for line in body):
        stats['inherited'] += 1
        return body
    stats['source'] += 1
    eol = _split_eol(header)[1] or '\n'
    idx = [i for i, line in enumerate(body) if TABLE_SOURCE_RE.match(line)]
    existing_git, indent = None, ''
    for i in idx:
        m = TABLE_SOURCE_RE.match(body[i])
        indent = indent or m.group('indent')
        if m.group('key') == 'git':
            pairs = parse_body(_split_eol(body[i])[0])
            existing_git = unquote(pairs[0][1]) if pairs else None
    new_lines = [f'{indent}{k} = {v}{eol}' for k, v in render_source(spec, existing_git=existing_git)]
    insert_at = idx[0] if idx else 0
    kept = [line for i, line in enumerate(body) if i not in idx]
    new_body = kept[:insert_at] + new_lines + kept[insert_at:]
    if new_body != body:
        old = '; '.join(_split_eol(body[i])[0].strip() for i in idx) or '(no source keys)'
        new = '; '.join(_split_eol(line)[0].strip() for line in new_lines)
        name = _split_eol(header)[0].strip()
        changes.append((f'{name} {old}', f'{name} {new}'))
    return new_body


def rewrite(text, spec):
    """Rewrite every bot-ad-closer source declaration in dependency tables.

    Returns (new_text, [(old, new)], {'source': n, 'inherited': m}).
    """
    changes, stats = [], {'source': 0, 'inherited': 0}
    out = []

    def flush(header, segments, body):
        # Top-level keys before any header have segments == [] and are never dependencies.
        if header is not None and segments and segments[-1] == CRATE and is_dep_table(segments[:-1]):
            out.extend(_rewrite_table(header, body, spec, changes, stats))
        elif is_dep_table(segments):
            out.extend(_rewrite_inline(line, spec, changes, stats) for line in body)
        else:
            out.extend(body)

    header, segments, body = None, [], []
    for line in text.splitlines(keepends=True):
        if ANY_HEADER_RE.match(line):
            flush(header, segments, body)
            out.append(line)
            m = HEADER_RE.match(_split_eol(line)[0])  # [[array]] headers end a block but are never deps
            header, segments, body = line, (split_key(m.group('name')) or []) if m else [], []
        else:
            body.append(line)
    flush(header, segments, body)
    return ''.join(out), changes, stats


def rewrite_text(text, spec):
    """Rewrite bot-ad-closer declarations. Returns (new_text, [(old, new)])."""
    new_text, changes, _ = rewrite(text, spec)
    return new_text, changes


def iter_dep_entries(data):
    """Yield (location, entry) for every bot-ad-closer dependency in parsed Cargo.toml data."""
    tables = [(t, data.get(t)) for t in DEP_TABLES]
    for cfg, tdata in (data.get('target') or {}).items():
        if isinstance(tdata, dict):
            tables += [(f'target.{cfg}.{t}', tdata.get(t)) for t in DEP_TABLES]
    tables.append(('workspace.dependencies', (data.get('workspace') or {}).get('dependencies')))
    for where, table in tables:
        if not isinstance(table, dict):
            continue
        for name, entry in table.items():
            if name == CRATE or (isinstance(entry, dict) and entry.get('package') == CRATE):
                yield f'{where}.{name}', entry


def cross_check(text, spec):
    """Parse text with tomllib and report bot-ad-closer entries that do not match spec.

    Returns (problems, {'source': n, 'inherited': m}). Raises ValueError on invalid TOML.
    """
    data = tomllib.loads(text)
    problems, counts = [], {'source': 0, 'inherited': 0}
    expected = {k: unquote(v) for k, v in render_source(spec, existing_git='')}
    for where, entry in iter_dep_entries(data):
        if isinstance(entry, dict) and entry.get('workspace') is True:
            counts['inherited'] += 1
            continue
        counts['source'] += 1
        if not isinstance(entry, dict):
            problems.append(f'{where}: unsupported form {entry!r}; use an inline table or [.. .{CRATE}] table')
            continue
        present = {k: entry[k] for k in SOURCE_KEYS if k in entry}
        want_keys = set(expected)
        mismatch = set(present) != want_keys or any(
            k != 'git' and present.get(k) != v for k, v in expected.items()
        )
        if 'git' in spec and present.get('git') != spec['git']:
            mismatch = True
        if mismatch:
            problems.append(f'{where}: not rewritten (found {present}); edit it by hand or use a supported form')
    return problems, counts


def is_workspace_manifest(text):
    """True when the manifest defines a [workspace] (validate all members with --workspace)."""
    if tomllib is not None:
        try:
            return 'workspace' in tomllib.loads(text)
        except ValueError:
            pass
    return bool(WORKSPACE_HEADER_RE.search(text))


def validate_cmds(workspace=False):
    """VALIDATE_CMDS, with --workspace after the subcommand for workspace manifests."""
    if not workspace:
        return VALIDATE_CMDS
    return tuple(cmd[:2] + ('--workspace',) + cmd[2:] for cmd in VALIDATE_CMDS)


def read_manifest(path):
    """Read a manifest keeping its line endings (CRLF stays CRLF when written back)."""
    with open(path, encoding='utf-8', newline='') as fh:
        return fh.read()


def normalize_path(path):
    """Absolute, forward-slash path for a Cargo `path` dependency."""
    return Path(path).expanduser().resolve().as_posix()


def declares_dependency(text):
    """True when text declares bot-ad-closer in any dependency table (including inherited)."""
    if CRATE not in text:
        return False
    _, _, stats = rewrite(text, {'path': '.'})
    if stats['source'] or stats['inherited']:
        return True
    if tomllib is not None:
        try:
            return any(True for _ in iter_dep_entries(tomllib.loads(text)))
        except ValueError:
            return False
    return False


def find_manifests(root):
    """Cargo.toml files under root declaring bot-ad-closer (skips target/, .git/, the crate itself)."""
    root = Path(root).resolve()
    found = []
    for dirpath, dirnames, filenames in os.walk(root):
        cur = Path(dirpath)
        dirnames[:] = sorted(
            d for d in dirnames
            if d not in SKIP_DIRS and not (cur.name == 'modules' and d == CRATE)
        )
        if 'Cargo.toml' in filenames:
            manifest = cur / 'Cargo.toml'
            if declares_dependency(read_manifest(manifest)):
                found.append(manifest)
    return found


def run_validation(manifest_dir, workspace=False):
    """Run cargo check/clippy/test in manifest_dir; stop at the first failure."""
    results = []
    for cmd in validate_cmds(workspace):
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
    receipt = {
        'dry_run': dry_run, 'spec': spec, 'updated': [], 'unchanged': [], 'inherited': [],
        'errors': [], 'cross_check': 'tomllib' if tomllib else 'skipped (needs Python 3.11+)', 'ok': True,
    }
    sources = 0
    for manifest in manifests:
        manifest = Path(manifest)
        text = read_manifest(manifest)
        new_text, changes, stats = rewrite(text, spec)
        if tomllib is not None:
            try:
                problems, stats = cross_check(new_text, spec)
            except ValueError as e:
                problems = [f'rewritten manifest is not valid TOML: {e}']
            if problems:
                receipt['errors'].append({'manifest': str(manifest), 'problems': problems})
                receipt['ok'] = False
                continue  # never write a manifest that fails the cross-check
        if not stats['source']:
            if stats['inherited']:
                receipt['inherited'].append(str(manifest))
            else:
                receipt['errors'].append({'manifest': str(manifest), 'problems': [f'no {CRATE} dependency declared']})
                receipt['ok'] = False
            continue
        sources += 1
        if changes and not dry_run:
            with open(manifest, 'w', encoding='utf-8', newline='') as fh:
                fh.write(new_text)
        validation = None
        if validate and not dry_run:
            validation = run_validation(manifest.parent, workspace=is_workspace_manifest(new_text))
            if any(r['exit'] for r in validation):
                receipt['ok'] = False
        if changes:
            entry = {'manifest': str(manifest), 'changes': [{'old': o, 'new': n} for o, n in changes]}
            if validation is not None:
                entry['validation'] = validation
            receipt['updated'].append(entry)
        else:
            receipt['unchanged'].append(str(manifest))
            if validation is not None:
                receipt.setdefault('unchanged_validation', []).append(
                    {'manifest': str(manifest), 'validation': validation})
    if manifests and not sources and receipt['ok']:
        receipt['ok'] = False
        receipt['error'] = f'only workspace-inherited {CRATE} entries found; bump the workspace root manifest'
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
    parser.add_argument('--validate', action='store_true',
                        help='Run cargo check, clippy -D warnings and test (also when already at the target ref).')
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
        receipt['error'] = f'no Cargo.toml declaring {CRATE} found'
    print(json.dumps(receipt, indent=2))
    return 0 if receipt['ok'] else 1


if __name__ == '__main__':
    sys.exit(main())
