import contextlib
import copy
import hashlib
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
import release_manifest as rm

TEMPLATE = {
    'schema': 1,
    'name': 'fillwords',
    'version': '0.2.0',
    'protocol': 1,
    'minManagerVersion': '0.1.0',
    'package': 'com.openmygame.games.android.fillwordsoffline',
    'versionCodes': [300871],
    'root': 'optional',
    'platforms': {
        'windows-adb': {
            'file': 'fillwords-0.2.0-windows-x86_64.exe',
            'sha256': '0' * 64,
            'size': 0,
            'arch': 'x86_64',
        },
        'android-local': {
            'file': 'fillwords-0.2.0-android-aarch64',
            'sha256': '0' * 64,
            'size': 0,
            'arch': 'aarch64',
            'shells': ['su', 'shizuku'],
        },
    },
    'assets': [
        {
            'name': 'injector',
            'file': 'fillwords-inject-0.2.0.jar',
            'sha256': '0' * 64,
            'size': 0,
            'platforms': ['windows-adb', 'android-local'],
            'arg': '--injector-jar',
        }
    ],
    'futureKey': 'managers ignore unknown keys',
}

FILES = {
    'fillwords-1.0.0-beta.1-windows-x86_64.exe': b'MZ windows binary',
    'fillwords-1.0.0-beta.1-android-aarch64': b'\x7fELF android binary',
    'fillwords-inject-1.0.0-beta.1.jar': b'PK dex jar',
}


def run_cli(argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = rm.main(argv)
    return code, out.getvalue(), err.getvalue()


class ReleaseManifestTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        for name, body in FILES.items():
            (self.dist / name).write_bytes(body)
        self.template = self.root / 'bot.json'
        self.template.write_text(json.dumps(TEMPLATE), encoding='utf-8')

    def tearDown(self):
        self.tmp.cleanup()

    def release_manifest(self):
        data, errors = rm.build(self.template, '1.0.0-beta.1', self.dist)
        self.assertEqual(errors, [])
        return data

    # --- validate -------------------------------------------------------
    def test_template_is_valid_only_in_template_mode(self):
        self.assertEqual(rm.validate_manifest(TEMPLATE, template=True), [])
        errors = rm.validate_manifest(TEMPLATE)
        self.assertTrue(any('placeholder checksum' in e for e in errors), errors)
        self.assertTrue(any('.size' in e for e in errors), errors)

    def test_rejects_contract_violations(self):
        cases = [
            (('schema',), 2, 'schema'),
            (('schema',), True, 'schema'),
            (('protocol',), '1', 'protocol'),
            (('name',), 'Fill Words', 'name'),
            (('version',), '1.0', 'version'),
            (('version',), '01.0.0', 'version'),
            (('minManagerVersion',), 'latest', 'minManagerVersion'),
            (('package',), 'fillwords', 'package'),
            (('versionCodes',), [], 'versionCodes'),
            (('versionCodes',), [3, 2], 'versionCodes'),
            (('versionCodes',), [2, 2], 'versionCodes'),
            (('versionCodes',), [0], 'versionCodes'),
            (('root',), 'yes', 'root'),
            (('platforms',), {}, 'platforms'),
            (('platforms', 'ios'), {'file': 'x', 'sha256': '0' * 64, 'size': 1, 'arch': 'aarch64'}, 'unknown platform'),
            (('platforms', 'windows-adb', 'file'), '../evil.exe', '.file'),
            (('platforms', 'windows-adb', 'file'), 'dir/evil.exe', '.file'),
            (('platforms', 'windows-adb', 'file'), 'dir\\evil.exe', '.file'),
            (('platforms', 'windows-adb', 'file'), 'C:evil.exe', '.file'),
            (('platforms', 'windows-adb', 'sha256'), 'A' * 64, '.sha256'),
            (('platforms', 'windows-adb', 'sha256'), 'a' * 63, '.sha256'),
            (('platforms', 'windows-adb', 'size'), -1, '.size'),
            (('platforms', 'windows-adb', 'size'), 1.5, '.size'),
            (('platforms', 'windows-adb', 'arch'), 'arm', '.arch'),
            (('platforms', 'windows-adb', 'shells'), ['su'], 'only allowed for android-local'),
            (('platforms', 'android-local', 'shells'), [], '.shells'),
            (('platforms', 'android-local', 'shells'), ['root'], '.shells'),
            (('platforms', 'android-local', 'shells'), ['su', 'su'], '.shells'),
            (('assets',), {}, 'assets'),
            (('assets', 0, 'platforms'), ['ios'], '.platforms'),
            (('assets', 0, 'arg'), 'injector-jar', '.arg'),
            (('assets', 0, 'file'), 'fillwords-0.2.0-windows-x86_64.exe', 'unique'),
            (('assets', 0, 'file'), 'bot.json', 'reserved'),
        ]
        for path, value, expected in cases:
            data = copy.deepcopy(TEMPLATE)
            node = data
            for key in path[:-1]:
                node = node[key]
            node[path[-1]] = value
            errors = rm.validate_manifest(data, template=True)
            with self.subTest(path=path, value=value):
                self.assertTrue(any(expected in e for e in errors), errors)

    def test_missing_required_keys_and_non_object(self):
        self.assertEqual(rm.validate_manifest([]), ['manifest: must be a JSON object'])
        for key in ('schema', 'protocol', 'name', 'version', 'minManagerVersion', 'package', 'versionCodes', 'root', 'platforms'):
            data = copy.deepcopy(TEMPLATE)
            del data[key]
            with self.subTest(key=key):
                self.assertTrue(any(e.startswith(key) for e in rm.validate_manifest(data, template=True)))

    def test_semver_and_prerelease(self):
        for ok in ('0.1.0', '1.4.1-beta.2', '2.0.0-rc.1+build.5', '1.0.0+sha.abc'):
            self.assertTrue(rm.is_semver(ok), ok)
        for bad in ('1.0', 'v1.0.0', '1.0.0-', '1.0.0-01', '1.0.0.0', ''):
            self.assertFalse(rm.is_semver(bad), bad)
        self.assertTrue(rm.is_prerelease('1.4.1-beta.2'))
        self.assertFalse(rm.is_prerelease('1.4.1'))
        self.assertFalse(rm.is_prerelease('1.4.1+build'))

    # --- build ----------------------------------------------------------
    def test_build_versions_names_and_fills_checksums(self):
        data = self.release_manifest()
        self.assertEqual(data['version'], '1.0.0-beta.1')
        self.assertEqual(data['futureKey'], TEMPLATE['futureKey'])
        win = data['platforms']['windows-adb']
        self.assertEqual(win['file'], 'fillwords-1.0.0-beta.1-windows-x86_64.exe')
        body = FILES[win['file']]
        self.assertEqual(win['sha256'], hashlib.sha256(body).hexdigest())
        self.assertEqual(win['size'], len(body))
        self.assertEqual(data['assets'][0]['file'], 'fillwords-inject-1.0.0-beta.1.jar')
        written = json.loads((self.dist / 'bot.json').read_text(encoding='utf-8'))
        self.assertEqual(written, data)
        self.assertEqual(rm.validate_manifest(written), [])
        self.assertEqual(rm.verify_dist(written, self.dist), [])
        self.assertFalse(any(p.suffix == '.tmp' for p in self.dist.iterdir()))

    def test_build_writes_sha256sum_compatible_file(self):
        self.release_manifest()
        lines = (self.dist / 'SHA256SUMS.txt').read_text(encoding='utf-8').splitlines()
        names = [line.split('  ', 1)[1] for line in lines]
        self.assertEqual(names, sorted(list(FILES) + ['bot.json']))
        for line in lines:
            sha, name = line.split('  ', 1)
            self.assertEqual(sha, hashlib.sha256((self.dist / name).read_bytes()).hexdigest())

    def test_build_supports_version_placeholder(self):
        data = copy.deepcopy(TEMPLATE)
        data['platforms']['windows-adb']['file'] = 'fillwords-{version}-windows-x86_64.exe'
        self.template.write_text(json.dumps(data), encoding='utf-8')
        built = self.release_manifest()
        self.assertEqual(built['platforms']['windows-adb']['file'], 'fillwords-1.0.0-beta.1-windows-x86_64.exe')

    def test_build_fails_without_writing_when_a_file_is_missing(self):
        (self.dist / 'fillwords-inject-1.0.0-beta.1.jar').unlink()
        _, errors = rm.build(self.template, '1.0.0-beta.1', self.dist)
        self.assertTrue(any('fillwords-inject-1.0.0-beta.1.jar not found' in e for e in errors), errors)
        self.assertFalse((self.dist / 'bot.json').exists())
        self.assertFalse((self.dist / 'SHA256SUMS.txt').exists())

    def test_build_rejects_empty_file_and_invalid_template(self):
        (self.dist / 'fillwords-1.0.0-beta.1-android-aarch64').write_bytes(b'')
        _, errors = rm.build(self.template, '1.0.0-beta.1', self.dist)
        self.assertTrue(any('.size' in e for e in errors), errors)
        bad = copy.deepcopy(TEMPLATE)
        bad['root'] = 'maybe'
        self.template.write_text(json.dumps(bad), encoding='utf-8')
        _, errors = rm.build(self.template, '1.0.0-beta.1', self.dist)
        self.assertTrue(errors and all(e.startswith('template: ') for e in errors), errors)

    def test_build_rejects_bad_version_and_dist(self):
        with self.assertRaises(rm.ManifestError):
            rm.build(self.template, 'v1.0.0', self.dist)
        with self.assertRaises(rm.ManifestError):
            rm.build(self.template, '1.0.0', self.root / 'nope')
        with self.assertRaises(rm.ManifestError):
            rm.build(self.root / 'missing.json', '1.0.0', self.dist)

    # --- verify dist ----------------------------------------------------
    def test_verify_dist_detects_tampering(self):
        data = self.release_manifest()
        exe = self.dist / 'fillwords-1.0.0-beta.1-windows-x86_64.exe'
        exe.write_bytes(b'MZ windows binarY')  # same size, different content
        errors = rm.verify_dist(data, self.dist)
        self.assertTrue(any('sha256' in e for e in errors), errors)
        self.assertTrue(any('SHA256SUMS.txt: checksum mismatch' in e for e in errors), errors)
        exe.write_bytes(b'MZ')
        self.assertTrue(any('bytes, manifest says' in e for e in rm.verify_dist(data, self.dist)))
        exe.unlink()
        self.assertTrue(any('missing' in e for e in rm.verify_dist(data, self.dist)))

    # --- CLI ------------------------------------------------------------
    def test_cli_build_then_validate(self):
        code, out, err = run_cli(['build', '--manifest', str(self.template), '--version', '1.0.0-beta.1', '--dist', str(self.dist)])
        self.assertEqual(code, 0, err)
        payload = json.loads(out)
        self.assertTrue(payload['ok'])
        self.assertTrue(payload['prerelease'])
        self.assertEqual(len(payload['files']), 3)
        code, out, err = run_cli(['validate', str(self.dist / 'bot.json'), '--dist', str(self.dist)])
        self.assertEqual(code, 0, err)
        self.assertTrue(json.loads(out)['ok'])

    def test_cli_exit_codes(self):
        code, _, err = run_cli(['validate', str(self.template)])
        self.assertEqual(code, 1)
        self.assertIn('placeholder checksum', err)
        self.assertEqual(run_cli(['validate', '--template', str(self.template)])[0], 0)
        self.assertEqual(run_cli(['validate', str(self.root / 'missing.json')])[0], 2)
        (self.root / 'broken.json').write_text('{', encoding='utf-8')
        self.assertEqual(run_cli(['validate', str(self.root / 'broken.json')])[0], 2)
        code, out, _ = run_cli(['build', '--manifest', str(self.template), '--version', '2.0.0', '--dist', str(self.dist)])
        self.assertEqual(code, 1)
        self.assertFalse(json.loads(out)['ok'])
        with self.assertRaises(SystemExit):
            run_cli(['build', '--dist', str(self.dist)])

    def test_installer_ships_the_tool(self):
        self.assertIn('tools/bot-kit', install_kit.ALWAYS_UPDATE_DIRS)
        with tempfile.TemporaryDirectory() as tmp:
            install_kit.install(tmp, dry_run=False, run_check=False)
            self.assertTrue((Path(tmp) / 'tools/bot-kit/release_manifest.py').is_file())


if __name__ == '__main__':
    unittest.main()
