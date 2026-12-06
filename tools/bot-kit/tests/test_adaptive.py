import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import game_cache as gc
import run_check as rc


class AdaptiveTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.apk = self.root / gc.GROUPS[0] / 'base.apk'
        self.apk.parent.mkdir(parents=True)
        self.apk.write_bytes(b'one')

    def test_fast_reuses_metadata(self):
        old = gc.inventory(self.root)
        with patch.object(gc, 'digest', side_effect=AssertionError('unexpected reread')):
            new = gc.inventory(self.root, old)
        self.assertEqual(gc.fingerprint(old), gc.fingerprint(new))

    def test_fast_detects_modified_and_full_ignores_metadata_only_change(self):
        old = gc.inventory(self.root)
        self.apk.touch()
        self.assertEqual(gc.fingerprint(old), gc.fingerprint(gc.inventory(self.root)))
        self.apk.write_bytes(b'changed')
        self.assertEqual(gc.compare(old, gc.inventory(self.root, old))['changed'], [gc.GROUPS[0] + '/base.apk'])

    def test_v1_compatible(self):
        old = gc.inventory(self.root)
        legacy = {**old, 'schema': 1, 'files': {p: gc.content(r) for p, r in old['files'].items()}}
        gc.save(self.root, legacy)
        self.assertEqual(gc.load(self.root), legacy)
        self.assertEqual(gc.fingerprint(old), gc.fingerprint(legacy))

    def test_bad_snapshot(self):
        old = gc.inventory(self.root)
        old['files'][gc.GROUPS[0] + '/base.apk']['sha256'] = 'broken'
        gc.save(self.root, old)
        with self.assertRaises(ValueError):
            gc.load(self.root)

    def test_native_status_and_log(self):
        code, record = rc.run(self.root, self.root, [sys.executable, '-c', 'print("detail"); raise SystemExit(7)'], [gc.GROUPS[0] + '/base.apk'], 10, 2, False)
        self.assertEqual(code, 7)
        self.assertTrue(record['declared_inputs_unchanged'])
        self.assertIn('detail', (self.root / record['log']).read_text())
        self.assertEqual(json.loads((self.root / record['receipt']).read_text())['exit_code'], 7)

    def test_timeout(self):
        code, record = rc.run(self.root, self.root, [sys.executable, '-c', 'import time; time.sleep(5)'], [], 1, 0, False)
        self.assertEqual((code, record['state']), (124, 'timeout'))
        self.assertFalse(record['declared_inputs_unchanged'])

    def test_input_changed(self):
        rel = gc.GROUPS[0] + '/base.apk'
        code, record = rc.run(self.root, self.root, [sys.executable, '-c', f'from pathlib import Path; Path({rel!r}).write_bytes(b"two")'], [rel], 10, 0, False)
        self.assertEqual(code, 0)
        self.assertFalse(record['declared_inputs_unchanged'])

    def test_rtk_fallback_and_selection(self):
        with patch.object(rc.shutil, 'which', return_value=None):
            self.assertEqual(rc.command_for(['cargo', 'test'], True), (['cargo', 'test'], 'native'))
        with patch.object(rc.shutil, 'which', return_value='/fake/rtk'):
            self.assertEqual(rc.command_for(['cargo', 'clippy', '--', '-D', 'warnings'], True)[0], ['rtk', 'cargo', 'clippy', '--', '-D', 'warnings'])
            self.assertEqual(rc.command_for(['cargo', 'fmt'], True)[1], 'native')
