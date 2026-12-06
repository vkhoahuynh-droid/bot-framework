import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('game_cache', Path(__file__).resolve().parents[1] / 'game_cache.py')
gc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gc)

class InventoryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.app = self.root / gc.GROUPS[0]
        self.data = self.root / gc.GROUPS[1]
        self.app.mkdir(parents=True)
        self.data.mkdir(parents=True)

    def test_changes(self):
        apk = self.app / 'base.apk'
        apk.write_bytes(b'a')
        old = gc.inventory(self.root)
        self.assertEqual(old['groups'][gc.GROUPS[1]], 'empty')
        self.assertEqual(gc.fingerprint(old), gc.fingerprint(gc.inventory(self.root)))
        apk.write_bytes(b'b')
        new_file = self.data / 'puzzle.json'
        new_file.write_text('{}')
        new = gc.inventory(self.root)
        diff = gc.compare(old, new)
        self.assertEqual(diff['changed'], ['data/app/game/base.apk'])
        self.assertEqual(diff['added'], ['data/data/game/puzzle.json'])
        apk.unlink()
        self.assertEqual(gc.compare(new, gc.inventory(self.root))['removed'], ['data/app/game/base.apk'])

    def test_missing(self):
        self.data.rmdir()
        self.assertEqual(gc.inventory(self.root)['groups'][gc.GROUPS[1]], 'missing')

    def test_snapshot(self):
        import json
        inv = gc.inventory(self.root)
        gc.save(self.root, inv)
        self.assertEqual(json.loads((self.root / gc.CACHE).read_text()), inv)

    def test_symlink(self):
        target = self.root / 'outside.txt'
        target.write_text('not an input')
        try:
            (self.app / 'link').symlink_to(target)
        except OSError:
            self.skipTest('symlink creation not available')
        result = gc.inventory(self.root)
        self.assertEqual(len(result['issues']), 1)
        self.assertFalse(result['files'])

if __name__ == '__main__':
    unittest.main()
