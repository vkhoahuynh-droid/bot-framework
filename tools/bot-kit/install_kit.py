#!/usr/bin/env python3
"""Non-destructive installer for the Universal Bot Engineering Kit."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys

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
IGNORE_FILES = ('.gitignore', '.ignore')


def is_ignored_artifact(path):
    """Skip cache, build, zip, and runtime directories during installation."""
    parts = path.parts
    built_helper = any(a == 'injector' and b == 'build' for a, b in zip(parts, parts[1:]))
    return '__pycache__' in parts or 'target' in parts or built_helper or path.suffix in ('.pyc', '.zip')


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


def merge_claude_settings(src, dst, dry_run):
    """Merge kit .claude/settings.json keys without clobbering unrelated settings."""
    src_data = json.loads(src.read_text(encoding='utf-8'))
    if not dst.exists():
        if not dry_run:
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_text(json.dumps(src_data, indent=2) + '\n', encoding='utf-8')
        return 'created'
    dst_data = json.loads(dst.read_text(encoding='utf-8'))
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


def install(target, dry_run=False, force_context=False, run_check=True, with_rust_android_template=False):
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
    }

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
            if src.is_file() and not is_ignored_artifact(src.relative_to(KIT_ROOT)):
                copy_file(src, target / src.relative_to(KIT_ROOT), overwrite=True, dry_run=dry_run, actions=actions)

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
            cc_src, target / '.claude/settings.json', dry_run=dry_run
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
    args = parser.parse_args()
    result = install(
        args.target,
        dry_run=args.dry_run,
        force_context=args.force_context,
        run_check=not args.no_check,
        with_rust_android_template=args.with_rust_android_template,
    )
    print(json.dumps(result, indent=2))
    return 0 if result.get('check_config_exit', 0) == 0 else 1


if __name__ == '__main__':
    sys.exit(main())
