#!/usr/bin/env python3
"""Non-destructive installer for the Universal Bot Engineering Kit."""
import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bump_ad_closer  # noqa: E402

KIT_ROOT = Path(__file__).resolve().parents[2]
TOP_FILES = (
    'AGENTS.md',
    'CLAUDE.md',
    'EXECUTOR.md',
    'ENGINEERING.md',
    'MODEL-SETUP.md',
    'BOT-KIT-README.md',
    'CURRENT-BOT-PROMPT.txt',
    'MIGRATION-PROMPT.txt',
    'RESET-PROMPT.txt',
    'RESUME-PROMPT.txt',
    'START-PROMPT.txt',
)
ALWAYS_UPDATE_DIRS = ('protocols', '.codex', '.claude/agents', '.agents', 'tools/bot-kit')
EXTRA_FILES = ('tools/mumu_env.py',)
ENSURE_DIRS = ('artifacts', 'data/app/game', 'data/data/game')
RUST_ANDROID_TEMPLATE_DIR = 'templates/rust-android-driver'
TEMPLATE_EXCLUDE_FILES = frozenset({f'{RUST_ANDROID_TEMPLATE_DIR}/Cargo.lock'})
IGNORE_FILES = ('.gitignore', '.ignore')
AD_CLOSER_MANIFEST = 'modules/bot-ad-closer/Cargo.toml'
AD_CLOSER_GIT = bump_ad_closer.DEFAULT_GIT


def ad_closer_version(manifest=None):
    """Return the [package] version of modules/bot-ad-closer, or None if the crate is absent."""
    manifest = Path(manifest) if manifest else KIT_ROOT / AD_CLOSER_MANIFEST
    if not manifest.is_file():
        return None
    section = None
    for line in manifest.read_text(encoding='utf-8').splitlines():
        header = re.match(r'\s*\[([^\]]+)\]', line)
        if header:
            section = header.group(1).strip()
            continue
        m = re.match(r'\s*version\s*=\s*"([^"]+)"', line)
        if section == 'package' and m:
            return m.group(1)
    return None


def ad_closer_spec(git=None, tag=None, path=None):
    """Dependency spec for the copied template: local path, or pinned git + tag."""
    if path:
        return {'path': bump_ad_closer.normalize_path(path)}
    if not tag:
        version = ad_closer_version()
        if not version:
            raise FileNotFoundError(f'Cannot derive bot-ad-closer tag: {KIT_ROOT / AD_CLOSER_MANIFEST} missing')
        tag = f'ad-closer-v{version}'
    return {'git': git or AD_CLOSER_GIT, 'tag': tag}


def is_ignored_artifact(path):
    """Skip cache, build, zip, and runtime directories during installation."""
    parts = path.parts
    built_helper = any(a == 'injector' and b == 'build' for a, b in zip(parts, parts[1:]))
    return '__pycache__' in parts or 'target' in parts or built_helper or path.suffix in ('.pyc', '.zip')


def is_excluded_template_file(rel):
    """Template files never copied: the template's Cargo.lock pins the kit-local path source
    of bot-ad-closer (and stale versions), so the target bot must resolve its own lockfile."""
    return rel.as_posix() in TEMPLATE_EXCLUDE_FILES


def merge_ignore(src, dst, dry_run):
    """Append missing ignore lines from src into dst without removing existing rules."""
    src_lines = [line.rstrip('\r\n') for line in src.read_text(encoding='utf-8').splitlines()]
    if not dst.exists():
        if not dry_run:
            dst.write_text('\n'.join(src_lines) + '\n', encoding='utf-8')
        return 'created'
    existing = [line.rstrip('\r\n') for line in dst.read_text(encoding='utf-8').splitlines()]
    existing_set = set(existing)
    to_add = [line for line in src_lines if line and line not in existing_set]
    if not to_add:
        return 'unchanged'
    if not dry_run:
        merged = existing + ([''] if existing and existing[-1] != '' else []) + to_add
        dst.write_text('\n'.join(merged) + '\n', encoding='utf-8')
    return f'appended_{len(to_add)}'


LEGACY_AGENT_WARNING = (
    '{path}: "agent": "orchestrator" is still set from an older kit. The kit no longer makes the '
    'main Claude Code session run as the orchestrator agent; remove the "agent" key unless you '
    'deliberately want that. It was left unchanged.'
)


def merge_claude_settings(src, dst, dry_run, warnings=None):
    """Merge kit .claude/settings.json keys without clobbering unrelated settings.

    Appends a message to `warnings` (if given) when the existing file still pins
    "agent": "orchestrator" and the kit no longer sets it; the key is preserved.
    """
    src_data = json.loads(src.read_text(encoding='utf-8'))
    if not dst.exists():
        if not dry_run:
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_text(json.dumps(src_data, indent=2) + '\n', encoding='utf-8')
        return 'created'
    dst_data = json.loads(dst.read_text(encoding='utf-8'))
    if dst_data.get('agent') == 'orchestrator' and src_data.get('agent') != 'orchestrator':
        message = LEGACY_AGENT_WARNING.format(path=dst)
        if warnings is not None:
            warnings.append(message)
        else:
            print(f'WARNING: {message}', file=sys.stderr)
    merged = dict(dst_data)
    if 'agent' in src_data:
        merged.setdefault('agent', src_data['agent'])
    env = dict(merged.get('env', {}))
    for k, v in src_data.get('env', {}).items():
        env.setdefault(k, v)
    merged['env'] = env
    if merged == dst_data:
        return 'unchanged'
    if not dry_run:
        dst.write_text(json.dumps(merged, indent=2) + '\n', encoding='utf-8')
    return 'merged'


def copy_file(src, dst, overwrite, dry_run, actions):
    """Copy a single file if missing or overwrite is enabled."""
    if dst.exists() and not overwrite:
        actions['preserved'].append(str(dst))
        return
    if not dry_run:
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
    actions['copied'].append(str(dst))


def rewrite_ad_closer(src, dst, spec, dry_run, actions):
    """Copy the template Cargo.toml with its bot-ad-closer dependency rewritten to spec."""
    new_text, changes = bump_ad_closer.rewrite_text(src.read_text(encoding='utf-8'), spec)
    if not changes:
        raise ValueError(f'No inline bot-ad-closer dependency found in {src}')
    if not dry_run:
        dst.parent.mkdir(parents=True, exist_ok=True)
        with open(dst, 'w', encoding='utf-8', newline='') as fh:
            fh.write(new_text)
    actions['copied'].append(str(dst))
    actions['rewritten'].extend({'file': str(dst), 'old': old, 'new': new} for old, new in changes)


def install(
    target,
    dry_run=False,
    force_context=False,
    run_check=True,
    with_rust_android_template=False,
    ad_closer_git=None,
    ad_closer_tag=None,
    ad_closer_path=None,
):
    """Install the kit into target repository non-destructively."""
    target = Path(target).resolve()
    if not target.is_dir():
        raise FileNotFoundError(f'Target directory does not exist: {target}')
    if target == KIT_ROOT.resolve():
        raise ValueError(f'Refusing to install into the template root itself: {target}')
    actions = {
        'target': str(target),
        'dry_run': dry_run,
        'copied': [],
        'preserved': [],
        'created_dirs': [],
        'merged': {},
        'rewritten': [],
        'warnings': [],
    }
    template_manifest = f'{RUST_ANDROID_TEMPLATE_DIR}/Cargo.toml'
    ad_spec = ad_closer_spec(ad_closer_git, ad_closer_tag, ad_closer_path) if with_rust_android_template else None

    for name in TOP_FILES:
        src = KIT_ROOT / name
        if src.is_file():
            copy_file(src, target / name, overwrite=True, dry_run=dry_run, actions=actions)

    for rel_file in EXTRA_FILES:
        src = KIT_ROOT / rel_file
        if src.is_file():
            copy_file(src, target / rel_file, overwrite=True, dry_run=dry_run, actions=actions)

    update_dirs = list(ALWAYS_UPDATE_DIRS)
    if with_rust_android_template:
        update_dirs.append(RUST_ANDROID_TEMPLATE_DIR)

    for rel_dir in update_dirs:
        src_dir = KIT_ROOT / rel_dir
        if not src_dir.is_dir():
            continue
        for src in sorted(src_dir.rglob('*')):
            rel = src.relative_to(KIT_ROOT)
            if not src.is_file() or is_ignored_artifact(rel) or is_excluded_template_file(rel):
                continue
            if rel.as_posix() == template_manifest:
                rewrite_ad_closer(src, target / rel, ad_spec, dry_run, actions)
                continue
            copy_file(src, target / rel, overwrite=True, dry_run=dry_run, actions=actions)

    ctx_dir = KIT_ROOT / 'context'
    if ctx_dir.is_dir():
        for src in sorted(ctx_dir.rglob('*')):
            if src.is_file() and not is_ignored_artifact(src.relative_to(KIT_ROOT)):
                copy_file(src, target / src.relative_to(KIT_ROOT), overwrite=force_context, dry_run=dry_run, actions=actions)

    for rel_dir in ENSURE_DIRS:
        dst_dir = target / rel_dir
        if not dst_dir.exists():
            if not dry_run:
                dst_dir.mkdir(parents=True, exist_ok=True)
            actions['created_dirs'].append(str(dst_dir))

    for name in IGNORE_FILES:
        src = KIT_ROOT / name
        if src.is_file():
            actions['merged'][name] = merge_ignore(src, target / name, dry_run=dry_run)

    cc_src = KIT_ROOT / '.claude/settings.json'
    if cc_src.is_file():
        actions['merged']['.claude/settings.json'] = merge_claude_settings(
            cc_src, target / '.claude/settings.json', dry_run=dry_run, warnings=actions['warnings']
        )

    if run_check and not dry_run:
        proc = subprocess.run(
            [sys.executable, str(target / 'tools/bot-kit/check_config.py')],
            capture_output=True,
            text=True,
            check=False,
        )
        actions['check_config_exit'] = proc.returncode
        if proc.stdout.strip():
            actions['check_config'] = json.loads(proc.stdout)
    return actions


def main():
    parser = argparse.ArgumentParser(description='Install the Universal Bot Engineering Kit into a target repo.')
    parser.add_argument('--target', required=True, help='Target repository root directory.')
    parser.add_argument('--dry-run', action='store_true', help='Preview changes without writing files.')
    parser.add_argument('--force-context', action='store_true', help='Overwrite existing context/ files.')
    parser.add_argument('--with-rust-android-template', action='store_true', help='Also copy templates/rust-android-driver/.')
    parser.add_argument('--no-check', action='store_true', help='Skip running check_config.py after install.')
    parser.add_argument('--ad-closer-git', help=f'Git URL for bot-ad-closer (default: {AD_CLOSER_GIT}).')
    parser.add_argument('--ad-closer-tag', help='Git tag for bot-ad-closer (default: ad-closer-v<modules/bot-ad-closer version>).')
    parser.add_argument('--ad-closer-path', help='Use a local bot-ad-closer checkout instead of git (offline/local dev).')
    args = parser.parse_args()
    if args.ad_closer_path and (args.ad_closer_git or args.ad_closer_tag):
        parser.error('--ad-closer-path cannot be combined with --ad-closer-git/--ad-closer-tag')
    result = install(
        args.target,
        dry_run=args.dry_run,
        force_context=args.force_context,
        run_check=not args.no_check,
        with_rust_android_template=args.with_rust_android_template,
        ad_closer_git=args.ad_closer_git,
        ad_closer_tag=args.ad_closer_tag,
        ad_closer_path=args.ad_closer_path,
    )
    for message in result['warnings']:
        print(f'WARNING: {message}', file=sys.stderr)
    print(json.dumps(result, indent=2))
    return 0 if result.get('check_config_exit', 0) == 0 else 1


if __name__ == '__main__':
    sys.exit(main())
