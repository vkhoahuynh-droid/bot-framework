import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest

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


if __name__ == '__main__':
    unittest.main()
