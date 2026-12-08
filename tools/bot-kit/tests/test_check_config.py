from pathlib import Path
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_config

NEW_PROTOCOLS = (
    'protocols/android-e2e.md',
    'protocols/ad-closer.md',
    'protocols/bot-contract.md',
    'protocols/fix-loop.md',
    'protocols/ios-host.md',
    'protocols/windows-host.md',
)


class CheckConfigTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def write(self, rel, text='x\n'):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding='utf-8')
        return path

    def links(self):
        issues = []
        check_config.check_links(issues, root=self.root)
        return issues

    def test_required_files_include_on_demand_protocols(self):
        for rel in NEW_PROTOCOLS:
            self.assertIn(rel, check_config.REQUIRED_FILES)
            self.assertTrue((check_config.ROOT / rel).is_file(), rel)

    def test_rtk_protocol_folded_into_validation(self):
        self.assertNotIn('protocols/rtk.md', check_config.REQUIRED_FILES)
        self.assertFalse((check_config.ROOT / 'protocols/rtk.md').exists())
        validation = (check_config.ROOT / 'protocols/validation.md').read_text(encoding='utf-8')
        self.assertIn('## RTK', validation)

    def test_template_root_links_are_clean(self):
        issues = []
        check_config.check_links(issues)
        self.assertEqual(issues, [])

    def test_broken_links_in_new_scan_locations(self):
        self.write('protocols/modes.md')
        for rel in ('docs/guide.md', 'docs/prompt.txt', 'modules/m/README.md',
                    'templates/t/README.md', 'managers/w/README.md'):
            self.write(rel, 'See protocols/modes.md and protocols/missing.md.\n')
        issues = self.links()
        self.assertEqual(sorted(issues), sorted(
            f'Broken reference in {rel}: protocols/missing.md'
            for rel in ('docs/guide.md', 'docs/prompt.txt', 'modules/m/README.md',
                        'templates/t/README.md', 'managers/w/README.md')
        ))

    def test_relative_link_from_nested_readme_resolves_to_root(self):
        self.write('context/INDEX.md')
        self.write('modules/m/README.md', 'See [index](../../context/INDEX.md).\n')
        self.assertEqual(self.links(), [])

    def test_unscanned_locations_are_ignored(self):
        self.write('docs/deep/nested.md', 'protocols/missing.md\n')
        self.write('modules/m/src/notes.md', 'protocols/missing.md\n')
        self.write('docs/data.json', 'protocols/missing.md\n')
        self.assertEqual(self.links(), [])

    def test_existing_scan_locations_still_checked(self):
        self.write('AGENTS.md', 'context/gone.md\n')
        self.write('.agents/skills/s/SKILL.md', 'protocols/gone.md\n')
        self.assertEqual(sorted(self.links()), [
            'Broken reference in .agents/skills/s/SKILL.md: protocols/gone.md',
            'Broken reference in AGENTS.md: context/gone.md',
        ])

    def test_missing_optional_dirs_do_not_fail(self):
        self.assertEqual(self.links(), [])


if __name__ == '__main__':
    unittest.main()
