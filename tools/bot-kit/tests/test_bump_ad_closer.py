import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import bump_ad_closer

GIT_TOML = (
    '[package]\nname = "bot"\nversion = "0.1.0"\n\n[dependencies]\n'
    'bot-ad-closer = { git = "https://example.invalid/fork.git", tag = "ad-closer-v0.1.0" }\n'
)
PATH_TOML = (
    '[package]\nname = "bot"\nversion = "0.1.0"\n\n[dependencies]\n'
    'bot-ad-closer = { path = "../../modules/bot-ad-closer", features = ["x"] }  # pinned\n'
)
PLAIN_TOML = '[package]\nname = "other"\nversion = "0.1.0"\n\n[dependencies]\n'


class BumpAdCloserTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def write(self, rel, text):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding='utf-8')
        return path

    def run_main(self, *argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = bump_ad_closer.main(list(argv))
        return code, json.loads(out.getvalue())

    def test_bump_tag_preserves_git_url(self):
        bot = self.write('bot/Cargo.toml', GIT_TOML)
        code, receipt = self.run_main('--target', str(self.root), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 0)
        self.assertIn(
            'bot-ad-closer = { git = "https://example.invalid/fork.git", tag = "ad-closer-v0.2.0" }',
            bot.read_text(encoding='utf-8'),
        )
        self.assertEqual(len(receipt['updated']), 1)

    def test_switch_to_rev_defaults_git_and_keeps_extras(self):
        bot = self.write('Cargo.toml', PATH_TOML)
        code, _ = self.run_main('--manifest', str(bot), '--rev', 'abc123')
        self.assertEqual(code, 0)
        self.assertIn(
            f'bot-ad-closer = {{ git = "{bump_ad_closer.DEFAULT_GIT}", rev = "abc123", features = ["x"] }}  # pinned',
            bot.read_text(encoding='utf-8'),
        )

    def test_switch_to_path(self):
        bot = self.write('Cargo.toml', GIT_TOML)
        local = self.root / 'local-ad-closer'
        code, _ = self.run_main('--manifest', str(bot), '--path', str(local))
        self.assertEqual(code, 0)
        text = bot.read_text(encoding='utf-8')
        self.assertIn(f'bot-ad-closer = {{ path = "{local.resolve().as_posix()}" }}', text)
        self.assertNotIn('git =', text)

    def test_custom_git_overrides_existing(self):
        bot = self.write('Cargo.toml', GIT_TOML)
        code, _ = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.3.0', '--git', 'https://example.invalid/new.git')
        self.assertEqual(code, 0)
        self.assertIn(
            'bot-ad-closer = { git = "https://example.invalid/new.git", tag = "ad-closer-v0.3.0" }',
            bot.read_text(encoding='utf-8'),
        )

    def test_dry_run_writes_nothing(self):
        bot = self.write('Cargo.toml', GIT_TOML)
        code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.2.0', '--dry-run')
        self.assertEqual(code, 0)
        self.assertTrue(receipt['dry_run'])
        self.assertEqual(len(receipt['updated']), 1)
        self.assertEqual(bot.read_text(encoding='utf-8'), GIT_TOML)

    def test_untouched_manifests_and_skipped_dirs(self):
        bot = self.write('bot/Cargo.toml', GIT_TOML)
        other = self.write('other/Cargo.toml', PLAIN_TOML)
        built = self.write('bot/target/pkg/Cargo.toml', GIT_TOML)
        crate = self.write('modules/bot-ad-closer/Cargo.toml', GIT_TOML)
        found = bump_ad_closer.find_manifests(self.root)
        self.assertEqual(found, [bot.resolve()])
        code, _ = self.run_main('--target', str(self.root), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 0)
        self.assertEqual(other.read_text(encoding='utf-8'), PLAIN_TOML)
        self.assertEqual(built.read_text(encoding='utf-8'), GIT_TOML)
        self.assertEqual(crate.read_text(encoding='utf-8'), GIT_TOML)

    def test_no_manifests_is_an_error(self):
        self.write('other/Cargo.toml', PLAIN_TOML)
        code, receipt = self.run_main('--target', str(self.root), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 1)
        self.assertFalse(receipt['ok'])

    def test_already_current_is_unchanged(self):
        bot = self.write('Cargo.toml', GIT_TOML)
        code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.1.0')
        self.assertEqual(code, 0)
        self.assertEqual(receipt['unchanged'], [str(bot)])

    # --- --manifest without the dependency -------------------------------------------------
    def test_manifest_without_dependency_fails(self):
        other = self.write('Cargo.toml', PLAIN_TOML)
        code, receipt = self.run_main('--manifest', str(other), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 1)
        self.assertFalse(receipt['ok'])
        self.assertEqual(receipt['errors'][0]['manifest'], str(other))
        self.assertEqual(other.read_text(encoding='utf-8'), PLAIN_TOML)

    def test_manifest_with_patch_only_is_not_a_dependency(self):
        text = PLAIN_TOML + '\n[patch.crates-io]\nbot-ad-closer = { path = "../x" }\n'
        bot = self.write('Cargo.toml', text)
        code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 1)
        self.assertEqual(bot.read_text(encoding='utf-8'), text)

    # --- validation ----------------------------------------------------------------------
    def _fake_validation(self, exit_code=0):
        calls = []

        def fake(manifest_dir, workspace=False):
            calls.append((Path(manifest_dir), workspace))
            return [{'cmd': 'cargo check', 'exit': exit_code}]

        return calls, mock.patch.object(bump_ad_closer, 'run_validation', side_effect=fake)

    def test_validate_runs_when_already_at_target(self):
        bot = self.write('bot/Cargo.toml', GIT_TOML)
        calls, patch = self._fake_validation()
        with patch:
            code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.1.0', '--validate')
        self.assertEqual(code, 0)
        self.assertEqual(calls, [(bot.parent, False)])
        self.assertEqual(receipt['unchanged_validation'][0]['manifest'], str(bot))

    def test_validate_failure_when_already_at_target_is_nonzero(self):
        bot = self.write('Cargo.toml', GIT_TOML)
        _, patch = self._fake_validation(exit_code=101)
        with patch:
            code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.1.0', '--validate')
        self.assertEqual(code, 1)
        self.assertFalse(receipt['ok'])

    def test_dry_run_never_validates(self):
        bot = self.write('Cargo.toml', GIT_TOML)
        calls, patch = self._fake_validation()
        with patch:
            code, _ = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.1.0', '--validate', '--dry-run')
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])

    def test_validate_cmds_workspace_flag(self):
        self.assertEqual(bump_ad_closer.validate_cmds(False), bump_ad_closer.VALIDATE_CMDS)
        ws = bump_ad_closer.validate_cmds(True)
        self.assertEqual(ws[0], ('cargo', 'check', '--workspace', '--all-targets'))
        self.assertEqual(ws[1], ('cargo', 'clippy', '--workspace', '--all-targets', '--', '-D', 'warnings'))
        self.assertEqual(ws[2], ('cargo', 'test', '--workspace', '--all-targets'))

    # --- table syntax --------------------------------------------------------------------
    def test_table_syntax_rewrite_keeps_extras_and_comments(self):
        text = (
            '[package]\nname = "bot"\nversion = "0.1.0"\n\n'
            '[dependencies.bot-ad-closer]\n# pinned for release\n'
            'git = "https://example.invalid/fork.git"\ntag = "ad-closer-v0.1.0"\nfeatures = ["x"]\n\n'
            '[dependencies]\nserde = "1"\n'
        )
        bot = self.write('Cargo.toml', text)
        code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 0, receipt)
        new = bot.read_text(encoding='utf-8')
        self.assertIn(
            '[dependencies.bot-ad-closer]\n# pinned for release\n'
            'git = "https://example.invalid/fork.git"\ntag = "ad-closer-v0.2.0"\nfeatures = ["x"]\n',
            new,
        )
        self.assertIn('serde = "1"', new)
        self.assertEqual(len(receipt['updated'][0]['changes']), 1)

    def test_table_syntax_switch_to_path_drops_git_keys(self):
        text = (
            '[package]\nname = "bot"\nversion = "0.1.0"\n\n'
            '[dev-dependencies."bot-ad-closer"]\ngit = "https://example.invalid/x.git"\n'
            'branch = "main"\noptional = false\n'
        )
        bot = self.write('Cargo.toml', text)
        local = self.root / 'local'
        code, receipt = self.run_main('--manifest', str(bot), '--path', str(local))
        self.assertEqual(code, 0, receipt)
        new = bot.read_text(encoding='utf-8')
        self.assertIn(f'[dev-dependencies."bot-ad-closer"]\npath = "{local.resolve().as_posix()}"\noptional = false\n', new)
        self.assertNotIn('branch', new)
        self.assertNotIn('git =', new)

    def test_table_syntax_preserves_crlf(self):
        text = ('[package]\r\nname = "bot"\r\nversion = "0.1.0"\r\n\r\n'
                '[target.\'cfg(target_os = "android")\'.dependencies.bot-ad-closer]\r\n'
                'path = "../x"\r\n')
        bot = self.write('Cargo.toml', '')
        bot.write_bytes(text.encode('utf-8'))
        code, receipt = self.run_main('--manifest', str(bot), '--rev', 'abc123')
        self.assertEqual(code, 0, receipt)
        raw = bot.read_bytes().decode('utf-8')
        self.assertIn(f'git = "{bump_ad_closer.DEFAULT_GIT}"\r\nrev = "abc123"\r\n', raw)
        self.assertNotIn('\n', raw.replace('\r\n', ''))

    def test_find_manifests_detects_table_syntax(self):
        bot = self.write('bot/Cargo.toml', '[package]\nname = "b"\nversion = "0.1.0"\n'
                         '[dependencies.bot-ad-closer]\npath = "../x"\n')
        self.assertEqual(bump_ad_closer.find_manifests(self.root), [bot.resolve()])

    # --- workspaces ----------------------------------------------------------------------
    WS_ROOT = (
        '[workspace]\nmembers = ["bot"]\nresolver = "2"\n\n'
        '[workspace.dependencies]\nbot-ad-closer = { git = "https://example.invalid/fork.git", tag = "ad-closer-v0.1.0" }\n'
    )
    WS_MEMBER = (
        '[package]\nname = "bot"\nversion = "0.1.0"\n\n'
        '[dependencies]\nbot-ad-closer = { workspace = true, features = ["x"] }\n'
    )

    def test_workspace_root_rewritten_member_inherits(self):
        ws = self.write('Cargo.toml', self.WS_ROOT)
        member = self.write('bot/Cargo.toml', self.WS_MEMBER)
        calls, patch = self._fake_validation()
        with patch:
            code, receipt = self.run_main('--target', str(self.root), '--tag', 'ad-closer-v0.2.0', '--validate')
        self.assertEqual(code, 0, receipt)
        self.assertIn('tag = "ad-closer-v0.2.0"', ws.read_text(encoding='utf-8'))
        self.assertEqual(member.read_text(encoding='utf-8'), self.WS_MEMBER)
        self.assertEqual(receipt['inherited'], [str(member.resolve())])
        self.assertEqual(calls, [(ws.resolve().parent, True)])

    def test_member_only_with_inherited_dep_is_an_error(self):
        member = self.write('bot/Cargo.toml', self.WS_MEMBER)
        code, receipt = self.run_main('--manifest', str(member), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 1)
        self.assertIn('workspace', receipt['error'])
        self.assertEqual(member.read_text(encoding='utf-8'), self.WS_MEMBER)

    def test_workspace_table_inherited_is_untouched(self):
        text = '[package]\nname = "b"\nversion = "0.1.0"\n[dependencies.bot-ad-closer]\nworkspace = true\n'
        _, changes, stats = bump_ad_closer.rewrite(text, {'tag': 'ad-closer-v9'})
        self.assertEqual(changes, [])
        self.assertEqual(stats, {'source': 0, 'inherited': 1})

    def test_is_workspace_manifest(self):
        self.assertTrue(bump_ad_closer.is_workspace_manifest(self.WS_ROOT))
        self.assertTrue(bump_ad_closer.is_workspace_manifest('[workspace.dependencies]\nx = "1"\n'))
        self.assertFalse(bump_ad_closer.is_workspace_manifest(GIT_TOML))

    # --- tomllib cross-check -------------------------------------------------------------
    @unittest.skipIf(bump_ad_closer.tomllib is None, 'tomllib requires Python 3.11+')
    def test_cross_check_catches_unrewritten_dotted_key(self):
        text = GIT_TOML.replace(
            'bot-ad-closer = { git = "https://example.invalid/fork.git", tag = "ad-closer-v0.1.0" }\n',
            'bot-ad-closer.path = "../x"\n',
        )
        bot = self.write('Cargo.toml', text)
        code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 1)
        self.assertIn('not rewritten', receipt['errors'][0]['problems'][0])
        self.assertEqual(bot.read_text(encoding='utf-8'), text)

    @unittest.skipIf(bump_ad_closer.tomllib is None, 'tomllib requires Python 3.11+')
    def test_cross_check_catches_renamed_and_version_only(self):
        text = GIT_TOML + 'adc = { package = "bot-ad-closer", path = "../x" }\n'
        bot = self.write('Cargo.toml', text)
        code, receipt = self.run_main('--manifest', str(bot), '--tag', 'ad-closer-v0.2.0')
        self.assertEqual(code, 1)
        self.assertTrue(any('adc' in p for p in receipt['errors'][0]['problems']))
        self.assertEqual(bot.read_text(encoding='utf-8'), text, 'nothing written on cross-check failure')
        problems, counts = bump_ad_closer.cross_check(
            '[dependencies]\nbot-ad-closer = "0.1"\n', {'tag': 'ad-closer-v0.2.0'})
        self.assertEqual(counts['source'], 1)
        self.assertIn('unsupported form', problems[0])

    @unittest.skipIf(bump_ad_closer.tomllib is None, 'tomllib requires Python 3.11+')
    def test_cross_check_passes_after_rewrite_of_all_forms(self):
        text = (
            '[package]\nname = "b"\nversion = "0.1.0"\n'
            '[dependencies]\nbot-ad-closer = { path = "../x" }\n'
            '[target.\'cfg(unix)\'.dev-dependencies.bot-ad-closer]\npath = "../x"\n'
            '[workspace.dependencies]\n"bot-ad-closer" = { path = "../x" }\n'
        )
        spec = {'rev': 'abc'}
        new_text, changes, stats = bump_ad_closer.rewrite(text, spec)
        self.assertEqual(stats, {'source': 3, 'inherited': 0})
        self.assertEqual(len(changes), 3)
        problems, counts = bump_ad_closer.cross_check(new_text, spec)
        self.assertEqual(problems, [])
        self.assertEqual(counts['source'], 3)

    def test_inline_outside_dependency_tables_not_rewritten(self):
        text = '[package]\nname = "b"\nversion = "0.1.0"\n[[bin]]\nname = "x"\n[features]\nbot-ad-closer = { path = "x" }\n'
        new_text, changes, stats = bump_ad_closer.rewrite(text, {'tag': 't'})
        self.assertEqual(new_text, text)
        self.assertEqual(stats['source'], 0)


if __name__ == '__main__':
    unittest.main()
