import contextlib
import io
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_config
import experience as ex

REPO = TOOLS_DIR.parents[1]
SCRIPT = TOOLS_DIR / 'experience.py'

ENTRY = """# Experience entry: fillwords-bringup

- Date: 2026-11-02
- Bot/game: fillwords
- Stack/platform: rust / android-local
- Mode: Development
- Kit version/commit: abc1234
- Summary: New bot from the Rust template.

<!-- - [ignored] commented-out bullet -->

## What worked well
- [ignored] bullets outside friction/proposal sections are not items

## Friction, gaps & failures
- [ADB timeout] screencap drops after sleep (target: `tools/mumu_env.py`)
- [ocr] glyph confusion on bold font
- plain untagged gap

## Workarounds used
- manual reconnect

## Proposed framework improvements
- [adb-timeout] add bounded reconnect helper (target: templates/rust-android-driver/src/adb.rs) (status: proposed)
- [installer] copy injector build script (target: tools/bot-kit/install_kit.py)
- [area-tag] <change to make> (target: <path>) (status: proposed)
"""


def make_root(base):
    root = Path(base) / 'framework'
    (root / 'experience').mkdir(parents=True)
    shutil.copy2(REPO / 'experience/TEMPLATE.md', root / 'experience/TEMPLATE.md')
    (root / 'experience/index.json').write_text(json.dumps(ex.empty_index()), encoding='utf-8')
    return root


def run(root, *args):
    """Run the CLI in-process; return (exit code, parsed JSON stdout or raw text)."""
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = ex.main(['--framework-root', str(root), *args])
    text = out.getvalue()
    try:
        return code, json.loads(text)
    except ValueError:
        return code, text + err.getvalue()


def index(root):
    return json.loads((root / 'experience/index.json').read_text(encoding='utf-8'))


def item(root, item_id):
    data = index(root)
    return next(it for it in data['items'] + data['archived_items'] if it['id'] == item_id)


class ExperienceCliTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = make_root(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_init_entry_creates_file_and_session(self):
        code, res = run(self.root, 'init-entry', '--slug', 'Word Bot', '--bot', 'wordbot', '--stack', 'rust',
                        '--mode', 'Development', '--date', '2026-12-01', '--summary', 'first bot')
        self.assertEqual(code, 0)
        self.assertEqual(res['entry_path'], 'experience/entries/2026-12-01-word-bot.md')
        text = (self.root / res['entry_path']).read_text(encoding='utf-8')
        self.assertIn('# Experience entry: word-bot', text)
        self.assertIn('- Date: 2026-12-01', text)
        self.assertIn('- Bot/game: wordbot', text)
        self.assertIn('- Mode: Development', text)
        self.assertIn('- Summary: first bot', text)
        self.assertIn('## Friction, gaps & failures', text)
        sess = index(self.root)['sessions'][0]
        self.assertEqual((sess['slug'], sess['status'], sess['item_ids']), ('word-bot', 'recorded', []))
        self.assertIn('| 2026-12-01 | word-bot | wordbot |',
                      (self.root / 'experience/HISTORY.md').read_text(encoding='utf-8'))
        # The fresh entry is still a template: importing it yields no items.
        self.assertEqual(ex.parse_entry(text)['items'], [])
        code, msg = run(self.root, 'init-entry', '--slug', 'word-bot', '--bot', 'x', '--stack', 'y', '--mode', 'z',
                        '--date', '2026-12-02')
        self.assertEqual(code, 1)
        self.assertIn('already exists', msg)

    def test_add_bump_resolve_and_list(self):
        run(self.root, 'init-entry', '--slug', 's1', '--bot', 'b', '--stack', 't', '--mode', 'm', '--date', '2026-01-05')
        code, res = run(self.root, 'add-item', '--tag', 'ADB Timeout', '--summary', ' adb  drops ',
                        '--target', 'tools/mumu_env.py', '--session', 's1', '--note', 'n1', '--date', '2026-01-05')
        self.assertEqual((code, res), (0, {'added': 'EXP-001'}))
        run(self.root, 'add-item', '--tag', 'ocr', '--summary', 'glyphs', '--date', '2026-01-06')
        it = item(self.root, 'EXP-001')
        self.assertEqual((it['tag'], it['summary'], it['seen_in'], it['notes']), ('adb-timeout', 'adb drops', ['s1'], ['n1']))
        self.assertEqual(index(self.root)['next_item_id'], 3)
        self.assertEqual(index(self.root)['sessions'][0]['item_ids'], ['EXP-001'])

        code, res = run(self.root, 'bump', 'EXP-001', '--session', 's2', '--note', 'n2', '--date', '2026-02-01')
        self.assertEqual((code, res['count']), (0, 2))
        run(self.root, 'bump', 'EXP-001', '--session', 's2', '--note', 'n2', '--date', '2026-01-01')
        it = item(self.root, 'EXP-001')
        self.assertEqual(it['count'], 3)
        self.assertEqual(it['seen_in'], ['s1', 's2'])
        self.assertEqual(it['notes'], ['n1', 'n2'])
        self.assertEqual((it['first_seen'], it['last_seen']), ('2026-01-01', '2026-02-01'))

        code, _ = run(self.root, 'resolve', 'EXP-002', '--status', 'wontfix', '--note', 'font specific', '--date', '2026-03-01')
        self.assertEqual(code, 0)
        it = item(self.root, 'EXP-002')
        self.assertEqual((it['status'], it['resolution_note'], it['resolved_on']), ('wontfix', 'font specific', '2026-03-01'))
        code, msg = run(self.root, 'bump', 'EXP-002')
        self.assertEqual(code, 1)
        self.assertIn('wontfix', msg)
        self.assertEqual(run(self.root, 'bump', 'EXP-099')[0], 1)
        self.assertEqual(run(self.root, 'add-item', '--tag', 'x', '--summary', 'y', '--date', '2026-13-01')[0], 1)

        code, text = run(self.root, 'list')
        self.assertIn('EXP-001', text)
        self.assertNotIn('EXP-002', text)
        code, rows = run(self.root, 'list', '--status', 'all', '--json')
        self.assertEqual([r['id'] for r in rows], ['EXP-001', 'EXP-002'])
        code, rows = run(self.root, 'list', '--status', 'wontfix', '--json')
        self.assertEqual([(r['id'], r['archived']) for r in rows], [('EXP-002', False)])
        code, rows = run(self.root, 'list', '--status', 'all', '--tag', 'ADB timeout', '--json')
        self.assertEqual([r['id'] for r in rows], ['EXP-001'])

    def test_merge(self):
        for slug in ('s1', 's2', 's3'):
            run(self.root, 'init-entry', '--slug', slug, '--bot', 'b', '--stack', 't', '--mode', 'm', '--date', '2026-01-01')
        run(self.root, 'add-item', '--tag', 'adb', '--summary', 'keep', '--session', 's1', '--note', 'a', '--date', '2026-02-01')
        run(self.root, 'add-item', '--tag', 'adb', '--summary', 'drop1', '--target', 'tools/x.py', '--session', 's2',
            '--note', 'b', '--date', '2026-01-10')
        run(self.root, 'add-item', '--tag', 'adb', '--summary', 'drop2', '--session', 's1', '--date', '2026-03-01')
        run(self.root, 'bump', 'EXP-003', '--session', 's3', '--date', '2026-03-02')
        code, res = run(self.root, 'merge', 'EXP-001', 'EXP-002', 'EXP-003', '--summary', 'adb drops')
        self.assertEqual((code, res['count']), (0, 4))
        data = index(self.root)
        self.assertEqual([it['id'] for it in data['items']], ['EXP-001'])
        it = data['items'][0]
        self.assertEqual(it['summary'], 'adb drops')
        self.assertEqual(it['proposed_target'], 'tools/x.py')
        self.assertEqual(it['seen_in'], ['s1', 's2', 's3'])
        self.assertEqual((it['first_seen'], it['last_seen']), ('2026-01-10', '2026-03-02'))
        self.assertEqual(it['notes'], ['a', 'merged EXP-002: drop1', 'b', 'merged EXP-003: drop2'])
        self.assertEqual({s['slug']: s['item_ids'] for s in data['sessions']},
                         {'s1': ['EXP-001'], 's2': ['EXP-001'], 's3': ['EXP-001']})
        self.assertEqual(run(self.root, 'merge', 'EXP-001', 'EXP-001')[0], 1)
        self.assertEqual(run(self.root, 'merge', 'EXP-001', 'EXP-002')[0], 1)

    def test_prune_dry_run_and_real(self):
        for slug in ('s1', 's2'):
            run(self.root, 'init-entry', '--slug', slug, '--bot', 'b', '--stack', 't', '--mode', 'm', '--date', '2026-01-01')
        run(self.root, 'add-item', '--tag', 'adb', '--summary', 'a', '--session', 's1', '--date', '2026-01-01')
        run(self.root, 'add-item', '--tag', 'ocr', '--summary', 'b', '--session', 's1', '--date', '2026-01-01')
        run(self.root, 'add-item', '--tag', 'adb', '--summary', 'c', '--target', 'protocols/modes.md', '--session', 's2',
            '--date', '2026-01-01')
        run(self.root, 'add-item', '--tag', 'docs', '--summary', 'd', '--target', 'protocols/modes.md', '--date', '2026-01-01')
        run(self.root, 'resolve', 'EXP-001', '--status', 'applied', '--note', 'fixed', '--date', '2026-02-01')
        run(self.root, 'resolve', 'EXP-002', '--status', 'wontfix', '--date', '2026-02-01')
        before = {p: p.read_bytes() for p in (self.root / 'experience').rglob('*') if p.is_file()}

        code, res = run(self.root, 'prune', '--dry-run', '--delete-resolved-entries')
        self.assertEqual(code, 0)
        self.assertTrue(res['dry_run'])
        self.assertEqual(res['archived'], ['EXP-001', 'EXP-002'])
        self.assertEqual(res['deleted_entries'], ['experience/entries/2026-01-01-s1.md'])
        self.assertEqual(res['merge_candidates'], [{'key': 'target:protocols/modes.md', 'ids': ['EXP-003', 'EXP-004']}])
        after = {p: p.read_bytes() for p in (self.root / 'experience').rglob('*') if p.is_file()}
        self.assertEqual(before, after)

        run(self.root, 'resolve', 'EXP-004', '--status', 'applied', '--date', '2026-02-02')
        run(self.root, 'add-item', '--tag', 'adb', '--summary', 'e', '--date', '2026-01-01')
        code, res = run(self.root, 'prune')
        self.assertEqual(res['archived'], ['EXP-001', 'EXP-002', 'EXP-004'])
        self.assertEqual(res['merge_candidates'], [{'key': 'tag:adb', 'ids': ['EXP-003', 'EXP-005']}])
        self.assertEqual(res['deleted_entries'], [])
        self.assertTrue((self.root / 'experience/entries/2026-01-01-s1.md').is_file())
        data = index(self.root)
        self.assertEqual([it['id'] for it in data['items']], ['EXP-003', 'EXP-005'])
        self.assertEqual([it['id'] for it in data['archived_items']], ['EXP-001', 'EXP-002', 'EXP-004'])
        history = (self.root / 'experience/HISTORY.md').read_text(encoding='utf-8')
        archive = (self.root / 'experience/ARCHIVE.md').read_text(encoding='utf-8')
        self.assertNotIn('| EXP-001 |', history)
        self.assertIn('| EXP-001 | applied | adb | 1 | a | - | 2026-02-01 | fixed |', archive)
        self.assertIn('| EXP-004 | applied | docs |', archive)
        self.assertEqual(run(self.root, 'bump', 'EXP-001')[0], 1)

        code, res = run(self.root, 'prune', '--delete-resolved-entries')
        self.assertEqual(res['deleted_entries'], ['experience/entries/2026-01-01-s1.md'])
        self.assertFalse((self.root / 'experience/entries/2026-01-01-s1.md').exists())
        self.assertTrue((self.root / 'experience/entries/2026-01-01-s2.md').is_file())
        sessions = {s['slug']: s for s in index(self.root)['sessions']}
        self.assertEqual((sessions['s1']['status'], sessions['s1']['entry_path']), ('pruned', None))
        self.assertEqual(sessions['s2']['status'], 'recorded')
        self.assertEqual(run(self.root, 'list', '--status', 'archived', '--json')[1][0]['archived'], True)

    def test_import_parses_entry_and_dedups(self):
        src = Path(self.tmp.name) / 'experience-entry.md'
        src.write_text(ENTRY, encoding='utf-8')
        code, res = run(self.root, 'import', str(src))
        self.assertEqual(code, 0, res)
        self.assertEqual(res['session'], 'fillwords-bringup')
        self.assertEqual(res['entry_path'], 'experience/entries/2026-11-02-fillwords-bringup.md')
        self.assertEqual(res['added'], ['EXP-001', 'EXP-002', 'EXP-003', 'EXP-004'])
        self.assertEqual((self.root / res['entry_path']).read_text(encoding='utf-8'), ENTRY)
        data = index(self.root)
        sess = data['sessions'][0]
        self.assertEqual((sess['bot'], sess['stack'], sess['mode'], sess['status']),
                         ('fillwords', 'rust / android-local', 'Development', 'imported'))
        self.assertEqual(sess['summary'], 'New bot from the Rust template.')
        self.assertEqual(sess['item_ids'], ['EXP-001', 'EXP-002', 'EXP-003', 'EXP-004'])
        by_tag = {it['tag']: it for it in data['items']}
        self.assertEqual(sorted(by_tag), ['adb-timeout', 'general', 'installer', 'ocr'])
        adb = by_tag['adb-timeout']
        self.assertEqual(adb['summary'], 'screencap drops after sleep')
        self.assertEqual(adb['proposed_target'], 'tools/mumu_env.py')
        self.assertEqual(adb['notes'], ['proposal: add bounded reconnect helper'])
        self.assertEqual(by_tag['installer']['proposed_target'], 'tools/bot-kit/install_kit.py')
        self.assertEqual(by_tag['general']['summary'], 'plain untagged gap')
        self.assertEqual(adb['first_seen'], '2026-11-02')

        # Same entry again under a new slug: exact duplicates are bumped, not re-added.
        code, res = run(self.root, 'import', str(src), '--slug', 'again', '--date', '2026-11-09')
        self.assertEqual((res['added'], res['bumped']), ([], ['EXP-001', 'EXP-002', 'EXP-003', 'EXP-004']))
        self.assertEqual(item(self.root, 'EXP-001')['count'], 2)
        self.assertEqual(item(self.root, 'EXP-001')['seen_in'], ['fillwords-bringup', 'again'])
        self.assertEqual(item(self.root, 'EXP-001')['last_seen'], '2026-11-09')
        code, msg = run(self.root, 'import', str(src))
        self.assertEqual(code, 1)
        self.assertIn('already exists', msg)

    def test_import_merge_into_and_flags(self):
        run(self.root, 'add-item', '--tag', 'adb', '--summary', 'adb drops', '--date', '2026-01-01')
        src = Path(self.tmp.name) / 'e.md'
        src.write_text(ENTRY, encoding='utf-8')
        code, res = run(self.root, 'import', str(src), '--slug', 'merged', '--merge-into', 'EXP-001',
                        '--target', 'tools/bot-kit/x.py')
        self.assertEqual((code, res['added'], res['bumped']), (0, [], ['EXP-001']))
        it = item(self.root, 'EXP-001')
        self.assertEqual((it['count'], it['seen_in'], it['proposed_target']), (2, ['merged'], 'tools/bot-kit/x.py'))
        self.assertIn('[adb-timeout] screencap drops after sleep', it['notes'])
        self.assertEqual(index(self.root)['next_item_id'], 2)

        bare = Path(self.tmp.name) / 'bare.md'
        bare.write_text('Notes without structure.\n', encoding='utf-8')
        code, res = run(self.root, 'import', str(bare), '--date', '2026-12-01', '--tag', 'docs', '--summary', 'unclear')
        self.assertEqual((code, res['session'], res['added']), (0, 'bare', ['EXP-002']))
        self.assertEqual(run(self.root, 'import', str(bare), '--slug', 'x', '--tag', 'docs')[0], 1)
        self.assertEqual(run(self.root, 'import', str(bare), '--slug', 'y', '--merge-into', 'EXP-404')[0], 1)

    def test_import_from_bot_repo_with_framework_root(self):
        bot = Path(self.tmp.name) / 'bot-repo'
        (bot / 'artifacts').mkdir(parents=True)
        (bot / 'artifacts/experience-entry.md').write_text(ENTRY, encoding='utf-8')
        proc = subprocess.run(
            [sys.executable, str(SCRIPT), 'import', 'artifacts/experience-entry.md', '--framework-root', str(self.root)],
            cwd=bot, capture_output=True, text=True, check=False)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(json.loads(proc.stdout)['session'], 'fillwords-bringup')
        self.assertTrue((self.root / 'experience/entries/2026-11-02-fillwords-bringup.md').is_file())
        self.assertFalse((bot / 'experience').exists())
        proc = subprocess.run([sys.executable, str(SCRIPT), '--framework-root', str(bot), 'list'],
                              capture_output=True, text=True, check=False)
        self.assertEqual(proc.returncode, 1)
        self.assertIn('--framework-root', proc.stderr)

    def test_rendering_is_deterministic_and_sorted(self):
        run(self.root, 'add-item', '--tag', 'a', '--summary', 'low', '--date', '2026-01-01')
        run(self.root, 'add-item', '--tag', 'b', '--summary', 'high | pipe', '--target', 'x.md', '--date', '2026-01-01')
        run(self.root, 'add-item', '--tag', 'c', '--summary', 'newer', '--date', '2026-01-01')
        run(self.root, 'bump', 'EXP-002', '--date', '2026-01-02')
        run(self.root, 'bump', 'EXP-002', '--date', '2026-01-03')
        run(self.root, 'bump', 'EXP-001', '--date', '2026-01-02')
        run(self.root, 'bump', 'EXP-003', '--date', '2026-01-05')
        history = (self.root / 'experience/HISTORY.md').read_text(encoding='utf-8')
        self.assertTrue(history.startswith('<!-- Managed by tools/bot-kit/experience.py'))
        order = re.findall(r'^\| (EXP-\d+) \|', history, re.MULTILINE)
        self.assertEqual(order, ['EXP-002', 'EXP-003', 'EXP-001'])
        self.assertIn('high \\| pipe', history)
        self.assertIn('`x.md`', history)
        files = ('HISTORY.md', 'ARCHIVE.md')
        first = {f: (self.root / 'experience' / f).read_bytes() for f in files}
        self.assertEqual(run(self.root, 'render')[0], 0)
        self.assertEqual(first, {f: (self.root / 'experience' / f).read_bytes() for f in files})
        self.assertNotIn(b'\r\n', first['HISTORY.md'])
        data = index(self.root)
        self.assertEqual(ex.render_history(data).encode('utf-8'), first['HISTORY.md'])
        self.assertEqual(ex.render_archive(data).encode('utf-8'), first['ARCHIVE.md'])

    def test_invalid_index_is_rejected(self):
        (self.root / 'experience/index.json').write_text('{"schema": 2}', encoding='utf-8')
        code, msg = run(self.root, 'list')
        self.assertEqual(code, 1)
        self.assertIn('invalid index', msg)
        bad = ex.empty_index()
        bad['items'].append({'id': 'EXP-001', 'status': 'open'})
        self.assertTrue(any('next_item_id' in p for p in ex.validate_index(bad)))
        self.assertTrue(any('summary' in p for p in ex.validate_index(bad)))


class ExperienceRepoTests(unittest.TestCase):
    def test_repo_ledger_is_valid_and_rendered(self):
        data = json.loads((REPO / 'experience/index.json').read_text(encoding='utf-8'))
        self.assertEqual(ex.validate_index(data), [])
        self.assertEqual((REPO / 'experience/HISTORY.md').read_text(encoding='utf-8'), ex.render_history(data))
        self.assertEqual((REPO / 'experience/ARCHIVE.md').read_text(encoding='utf-8'), ex.render_archive(data))
        self.assertTrue((REPO / 'experience/entries/.gitkeep').is_file())

    def test_protocol_embeds_template_format(self):
        template = (REPO / 'experience/TEMPLATE.md').read_text(encoding='utf-8')
        protocol = (REPO / 'protocols/framework-improvement.md').read_text(encoding='utf-8')
        for line in template.splitlines():
            if line.startswith(('#', '- ')):
                self.assertIn(line, protocol)

    def test_check_config_template_root_checks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            issues = []
            check_config.check_experience(issues, root)
            self.assertEqual(issues, [])  # Not a template root: nothing required.
            (root / 'experience').mkdir()
            check_config.check_experience(issues, root)
            self.assertEqual(len(issues), 4)
            for name in ('TEMPLATE.md', 'HISTORY.md', 'ARCHIVE.md'):
                (root / 'experience' / name).write_text('x\n', encoding='utf-8')
            (root / 'experience/index.json').write_text(json.dumps(ex.empty_index()), encoding='utf-8')
            issues = []
            check_config.check_experience(issues, root)
            self.assertEqual(issues, ['experience/HISTORY.md is stale; run python tools/bot-kit/experience.py render',
                                      'experience/ARCHIVE.md is stale; run python tools/bot-kit/experience.py render'])
            (root / 'experience/index.json').write_text('{"schema": 1}', encoding='utf-8')
            issues = []
            check_config.check_experience(issues, root)
            self.assertTrue(issues and all(i.startswith('experience/index.json') for i in issues))


if __name__ == '__main__':
    unittest.main()
