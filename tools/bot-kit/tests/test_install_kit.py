import json
from pathlib import Path
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import install_kit


class InstallKitTests(unittest.TestCase):
    def test_fresh_install_and_check_config(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            res = install_kit.install(tmp, dry_run=False, run_check=True)
            self.assertEqual(res['check_config_exit'], 0)
            self.assertTrue(res['check_config']['static_pass'])
            self.assertTrue((root / 'AGENTS.md').is_file())
            self.assertTrue((root / 'protocols/modes.md').is_file())
            self.assertTrue((root / 'tools/mumu_env.py').is_file())
            self.assertTrue((root / 'tools/bot-kit/apk_recon.py').is_file())
            self.assertTrue((root / 'artifacts').is_dir())
            self.assertTrue((root / 'data/app/game').is_dir())
            self.assertTrue((root / 'data/data/game').is_dir())
            self.assertFalse((root / 'templates/rust-android-driver').exists())
            self.assertTrue((root / '.gitignore').is_file())
            self.assertTrue((root / '.ignore').is_file())
            cc = json.loads((root / '.claude/settings.json').read_text(encoding='utf-8'))
            self.assertNotIn('agent', cc)
            self.assertEqual(cc['env']['CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS'], '1')

    def test_experience_ledger_stays_in_template_root(self):
        self.assertTrue((install_kit.KIT_ROOT / 'experience/index.json').is_file())
        self.assertTrue((install_kit.KIT_ROOT / 'IMPROVE-FRAMEWORK-PROMPT.txt').is_file())
        self.assertNotIn('IMPROVE-FRAMEWORK-PROMPT.txt', install_kit.TOP_FILES)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            res = install_kit.install(tmp, dry_run=False, run_check=True)
            self.assertEqual(res['check_config_exit'], 0, res.get('check_config'))
            self.assertTrue(res['check_config']['static_pass'])
            self.assertFalse((root / 'experience').exists())
            self.assertFalse((root / 'IMPROVE-FRAMEWORK-PROMPT.txt').exists())
            self.assertTrue((root / 'protocols/framework-improvement.md').is_file())
            self.assertTrue((root / 'tools/bot-kit/experience.py').is_file())
            self.assertFalse(any('experience' in Path(p).parts for p in res['copied']))

    def test_opt_in_rust_android_template(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            res = install_kit.install(
                tmp, dry_run=False, run_check=True, with_rust_android_template=True
            )
            self.assertEqual(res['check_config_exit'], 0)
            self.assertTrue((root / 'templates/rust-android-driver/Cargo.toml').is_file())
            self.assertTrue((root / 'templates/rust-android-driver/src/adb.rs').is_file())
            self.assertTrue((root / 'templates/rust-android-driver/src/ad.rs').is_file())
            self.assertTrue(
                (root / 'templates/rust-android-driver/injector/src/bot/inject/Main.java').is_file()
            )

    def test_skips_build_outputs(self):
        skip = install_kit.is_ignored_artifact
        self.assertTrue(skip(Path('templates/rust-android-driver/injector/build/bot-inject.jar')))
        self.assertTrue(skip(Path('templates/rust-android-driver/target/debug/x')))
        self.assertFalse(skip(Path('templates/rust-android-driver/injector/build.ps1')))
        self.assertFalse(skip(Path('templates/rust-android-driver/src/build.rs')))

    def test_preserves_context_and_merges_ignore_and_claude(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'context').mkdir()
            (root / 'context/state.md').write_text('POPULATED STATE\n', encoding='utf-8')
            (root / '.gitignore').write_text('target/\n', encoding='utf-8')
            (root / '.claude').mkdir()
            (root / '.claude/settings.json').write_text(
                json.dumps({'custom': True, 'agent': 'orchestrator', 'env': {'CUSTOM_ENV': '1'}}),
                encoding='utf-8',
            )

            res = install_kit.install(tmp, dry_run=False, run_check=True)
            self.assertEqual(res['check_config_exit'], 0)
            self.assertEqual((root / 'context/state.md').read_text(encoding='utf-8'), 'POPULATED STATE\n')
            gi = (root / '.gitignore').read_text(encoding='utf-8')
            self.assertIn('target/', gi)
            self.assertIn('data/', gi)
            cc = json.loads((root / '.claude/settings.json').read_text(encoding='utf-8'))
            self.assertTrue(cc['custom'])
            self.assertEqual(cc['env']['CUSTOM_ENV'], '1')
            self.assertEqual(cc['agent'], 'orchestrator')

    def test_merge_claude_does_not_inject_null_agent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / '.claude').mkdir()
            (root / '.claude/settings.json').write_text(
                json.dumps({'custom': True, 'env': {'CUSTOM_ENV': '1'}}),
                encoding='utf-8',
            )
            res = install_kit.install(tmp, dry_run=False, run_check=True)
            self.assertEqual(res['check_config_exit'], 0)
            cc = json.loads((root / '.claude/settings.json').read_text(encoding='utf-8'))
            self.assertNotIn('agent', cc)
            self.assertEqual(cc['env']['CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH'], '1')

    def test_dry_run_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            res = install_kit.install(tmp, dry_run=True, run_check=True)
            self.assertTrue(res['dry_run'])
            self.assertFalse((root / 'AGENTS.md').exists())
            self.assertFalse((root / '.gitignore').exists())
            self.assertFalse((root / 'tools/mumu_env.py').exists())
            self.assertFalse((root / 'artifacts').exists())
            self.assertFalse((root / 'data/app/game').exists())

    def test_refuses_template_root_install(self):
        with self.assertRaises(ValueError):
            install_kit.install(install_kit.KIT_ROOT, dry_run=True)


if __name__ == '__main__':
    unittest.main()
