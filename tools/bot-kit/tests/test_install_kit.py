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

    def _template_toml(self, root):
        return (root / 'templates/rust-android-driver/Cargo.toml').read_text(encoding='utf-8')

    def test_ad_closer_default_git_tag_rewrite(self):
        version = install_kit.ad_closer_version()
        self.assertTrue(version)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            res = install_kit.install(tmp, run_check=False, with_rust_android_template=True)
            expected = (
                f'bot-ad-closer = {{ git = "{install_kit.AD_CLOSER_GIT}", tag = "ad-closer-v{version}" }}'
            )
            text = self._template_toml(root)
            self.assertIn(expected, text)
            self.assertNotIn('../../modules/bot-ad-closer', text)
            self.assertEqual(len(res['rewritten']), 1)
            self.assertEqual(res['rewritten'][0]['new'], expected)
            self.assertFalse((root / 'templates/rust-android-driver/Cargo.lock').exists())

    def test_ad_closer_custom_git_and_tag(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            install_kit.install(
                tmp, run_check=False, with_rust_android_template=True,
                ad_closer_git='https://example.invalid/fork.git', ad_closer_tag='ad-closer-v9.9.9',
            )
            self.assertIn(
                'bot-ad-closer = { git = "https://example.invalid/fork.git", tag = "ad-closer-v9.9.9" }',
                self._template_toml(root),
            )

    def test_ad_closer_local_path_never_copies_lockfile(self):
        local = install_kit.KIT_ROOT / 'modules/bot-ad-closer'
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            res = install_kit.install(
                tmp, run_check=False, with_rust_android_template=True, ad_closer_path=str(local)
            )
            self.assertIn(f'bot-ad-closer = {{ path = "{local.resolve().as_posix()}" }}', self._template_toml(root))
            self.assertEqual(len(res['rewritten']), 1)
            self.assertFalse((root / 'templates/rust-android-driver/Cargo.lock').exists())
            self.assertFalse(any(p.endswith('Cargo.lock') for p in res['copied']))

    def test_lockfile_excluded_even_when_present_in_target(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            lock = root / 'templates/rust-android-driver/Cargo.lock'
            lock.parent.mkdir(parents=True)
            lock.write_text('# bot-owned lockfile\n', encoding='utf-8')
            res = install_kit.install(tmp, run_check=False, with_rust_android_template=True)
            self.assertEqual(lock.read_text(encoding='utf-8'), '# bot-owned lockfile\n')
            self.assertNotIn(str(lock), res['copied'])

    def test_is_excluded_template_file(self):
        self.assertTrue(install_kit.is_excluded_template_file(Path('templates/rust-android-driver/Cargo.lock')))
        self.assertFalse(install_kit.is_excluded_template_file(Path('templates/rust-android-driver/Cargo.toml')))
        self.assertFalse(install_kit.is_excluded_template_file(Path('managers/windows/Cargo.lock')))

    def test_legacy_orchestrator_agent_warns_and_is_preserved(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / '.claude').mkdir()
            (root / '.claude/settings.json').write_text(json.dumps({'agent': 'orchestrator'}), encoding='utf-8')
            res = install_kit.install(tmp, dry_run=True, run_check=False)
            self.assertEqual(len(res['warnings']), 1)
            self.assertIn('"agent": "orchestrator"', res['warnings'][0])

    def test_no_warning_without_legacy_agent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / '.claude').mkdir()
            (root / '.claude/settings.json').write_text(json.dumps({'agent': 'custom'}), encoding='utf-8')
            res = install_kit.install(tmp, run_check=False)
            self.assertEqual(res['warnings'], [])
        with tempfile.TemporaryDirectory() as tmp:
            res = install_kit.install(tmp, run_check=False)  # fresh install: file is created
            self.assertEqual(res['warnings'], [])

    def test_merge_claude_settings_warning_goes_to_stderr_without_list(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp) / 'src.json'
            dst = Path(tmp) / 'dst.json'
            src.write_text(json.dumps({'env': {'A': '1'}}), encoding='utf-8')
            dst.write_text(json.dumps({'agent': 'orchestrator'}), encoding='utf-8')
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                status = install_kit.merge_claude_settings(src, dst, dry_run=False)
            self.assertEqual(status, 'merged')
            self.assertIn('WARNING', err.getvalue())
            self.assertEqual(json.loads(dst.read_text(encoding='utf-8'))['agent'], 'orchestrator')

    def test_ad_closer_dry_run_records_rewrite_without_writing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            res = install_kit.install(tmp, dry_run=True, with_rust_android_template=True)
            self.assertEqual(len(res['rewritten']), 1)
            self.assertIn('git = ', res['rewritten'][0]['new'])
            self.assertFalse((root / 'templates').exists())
            self.assertFalse(any(p.endswith('Cargo.lock') for p in res['copied']))

    def test_ad_closer_version_parser(self):
        with tempfile.TemporaryDirectory() as tmp:
            manifest = Path(tmp) / 'Cargo.toml'
            manifest.write_text(
                '[workspace]\nversion = "0.0.0"\n[package]\nname = "x"\nversion = "1.2.3"\n'
                '[dependencies]\nfoo = { version = "4" }\n',
                encoding='utf-8',
            )
            self.assertEqual(install_kit.ad_closer_version(manifest), '1.2.3')
            self.assertIsNone(install_kit.ad_closer_version(Path(tmp) / 'missing.toml'))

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
            self.assertEqual(len(res['warnings']), 1)
            self.assertIn('orchestrator', res['warnings'][0])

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
