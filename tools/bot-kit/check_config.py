#!/usr/bin/env python3
"""Static check of kit role settings. Does not establish live client enforcement."""
import json
from pathlib import Path
import re
import shutil
import sys

ROOT = Path(__file__).resolve().parents[2]
REQUIRED_FILES = (
    'AGENTS.md',
    'EXECUTOR.md',
    'ENGINEERING.md',
    '.gitignore',
    '.ignore',
    'protocols/modes.md',
    'protocols/orchestration.md',
    'protocols/context-lifecycle.md',
    'protocols/validation.md',
    'protocols/android-e2e.md',
    'protocols/framework-improvement.md',
    'protocols/ad-closer.md',
    'protocols/bot-contract.md',
    'protocols/fix-loop.md',
    'protocols/ios-host.md',
    'protocols/windows-host.md',
    'context/INDEX.md',
    'context/orchestrator-checkpoint.md',
    'context/executor-checkpoint.md',
    '.agents/skills/android-rea/SKILL.md',
    '.agents/skills/solver-verification/SKILL.md',
    '.agents/skills/bot-maintenance/SKILL.md',
    '.agents/skills/bot-migration/SKILL.md',
)
# Template-root only (install_kit.py does not copy these into bot repos).
TEMPLATE_ROOT_FILES = (
    'experience/index.json',
    'experience/HISTORY.md',
    'experience/ARCHIVE.md',
    'experience/TEMPLATE.md',
)


def is_template_root(root=ROOT):
    return (root / 'experience').is_dir() or (root / 'managers').is_dir()


def check_experience(issues, root=ROOT):
    """In the template root, require the experience ledger and a valid schema-1 index."""
    if not is_template_root(root):
        return
    missing = [f for f in TEMPLATE_ROOT_FILES if not (root / f).is_file()]
    issues.extend(f'Missing template-root file: {f}' for f in missing)
    if 'experience/index.json' in missing:
        return
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    try:
        import experience
    finally:
        sys.path.pop(0)
    try:
        data = json.loads((root / 'experience/index.json').read_text(encoding='utf-8'))
    except ValueError as e:
        issues.append(f'experience/index.json: invalid JSON: {e}')
        return
    problems = experience.validate_index(data)
    issues.extend(f'experience/index.json: {p}' for p in problems)
    if problems:
        return
    for name, render in (('HISTORY.md', experience.render_history), ('ARCHIVE.md', experience.render_archive)):
        path = root / 'experience' / name
        if path.is_file() and path.read_text(encoding='utf-8') != render(data):
            issues.append(f'experience/{name} is stale; run python tools/bot-kit/experience.py render')


LINK_SCAN_GLOBS = (
    '*.md', '*.txt',
    'protocols/*.md', 'context/*.md', '.agents/**/*.md',
    'docs/*.md', 'docs/*.txt',
    'modules/*/README.md', 'templates/*/README.md', 'managers/*/README.md',
)


def check_links(issues, root=ROOT):
    """Verify referenced protocols/*.md and context/*.md files exist in the kit."""
    pattern = re.compile(r'\b((?:protocols|context)/[A-Za-z0-9_.-]+\.md)\b')
    scan_files = sorted({p for g in LINK_SCAN_GLOBS for p in root.glob(g) if p.is_file()})
    for path in scan_files:
        text = path.read_text(encoding='utf-8')
        for match in sorted(set(pattern.findall(text))):
            if not (root / match).is_file():
                issues.append(f'Broken reference in {path.relative_to(root).as_posix()}: {match}')


def main():
    try:
        import tomllib
    except ImportError:
        print('Static TOML check requires Python 3.11+. Other kit helpers use 3.9+.')
        return 2
    issues = []
    try:
        cfg = tomllib.loads((ROOT / '.codex/config.toml').read_text(encoding='utf-8'))
        worker = tomllib.loads((ROOT / '.codex/agents/executor.toml').read_text(encoding='utf-8'))
        cc = json.loads((ROOT / '.claude/settings.json').read_text(encoding='utf-8'))
        for name, actual, expected in (
            ('Codex model', cfg.get('model'), 'gpt-6.2-sol'),
            ('Codex effort', cfg.get('model_reasoning_effort'), 'medium'),
            ('Codex agents enabled', cfg.get('agents', {}).get('enabled'), True),
            ('Codex thread limit', cfg.get('agents', {}).get('max_concurrent_threads_per_session'), 1),
            ('Codex worker model', worker.get('model'), 'gpt-6.2-sol'),
            ('Codex worker effort', worker.get('model_reasoning_effort'), 'low'),
            ('Claude worker cap', cc.get('env', {}).get('CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS'), '1'),
            ('Claude depth cap', cc.get('env', {}).get('CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH'), '1'),
            ('Claude teams', cc.get('env', {}).get('CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS'), '0'),
            ('Claude fork', cc.get('env', {}).get('CLAUDE_CODE_FORK_SUBAGENT'), '0'),
        ):
            if actual != expected:
                issues.append(f'{name}: expected {expected!r}, got {actual!r}')
        if cc.get('agent') not in (None, 'orchestrator'):
            issues.append(f"Claude main role: expected None or 'orchestrator', got {cc.get('agent')!r}")
        for req_file in REQUIRED_FILES:
            if not (ROOT / req_file).is_file():
                issues.append(f'Missing required file: {req_file}')
        check_links(issues)
        check_experience(issues)
        for label, body in (('Codex executor', worker.get('developer_instructions', '')),
                            ('Claude executor', (ROOT / '.claude/agents/executor.md').read_text(encoding='utf-8'))):
            if not all(p in body for p in ('EXECUTOR.md', 'ENGINEERING.md')):
                issues.append(f'{label} missing canonical role references')
        # These kit frontmatter fields use simple one-line scalars only.
        for role, model in [('orchestrator', 'opus'), ('executor', 'sonnet')]:
            lines = (ROOT / f'.claude/agents/{role}.md').read_text(encoding='utf-8').splitlines()
            if not lines or lines[0] != '---' or '---' not in lines[1:]:
                raise ValueError(f'Missing {role} frontmatter')
            end = lines.index('---', 1)
            fields = dict(line.split(': ', 1) for line in lines[1:end] if ': ' in line)
            if fields.get('model') != model or fields.get('effort') != 'medium':
                issues.append(f'Claude {role} model/effort mismatch')
            tools = fields.get('tools', '').split(', ')
            if role == 'executor' and any(t.startswith(('Agent', 'Task', 'SendMessage')) for t in tools):
                issues.append('Claude executor has delegation tool')
            if role == 'orchestrator' and ('Agent(executor)' not in tools or 'SendMessage' not in tools or any(t.startswith('Agent') and t != 'Agent(executor)' for t in tools)):
                issues.append('Claude main role delegation allowlist differs')
    except (OSError, ValueError, TypeError, AttributeError) as e:
        issues.append(str(e))
    print(json.dumps({'static_pass': not issues, 'issues': issues,
                      'executables_on_path': {x: bool(shutil.which(x)) for x in ('codex', 'claude', 'agy', 'rea', 'rtk', 'cargo')},
                      'live_enforcement': 'not_verified',
                      'antigravity': 'Manually select native Orchestrator (Neon), Medium if available, Hydrogen native executor.'}, indent=2))
    return 1 if issues else 0


if __name__ == '__main__':
    sys.exit(main())
