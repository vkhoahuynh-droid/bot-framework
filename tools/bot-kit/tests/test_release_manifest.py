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


IOS_PLATFORM = {
    'file': 'fillwords-0.2.0-windows-ios-x86_64.exe',
    'sha256': '0' * 64,
    'size': 0,
    'arch': 'x86_64',
}
IOS_OBJECT = {'bundleId': 'com.example.fillwords', 'bundleVersions': ['412', '413.1']}

MULTI_TEMPLATE = copy.deepcopy(TEMPLATE)
MULTI_TEMPLATE['platforms']['windows-ios'] = copy.deepcopy(IOS_PLATFORM)
MULTI_TEMPLATE['ios'] = copy.deepcopy(IOS_OBJECT)

IOS_ONLY_TEMPLATE = {
    'schema': 1,
    'name': 'fillwords',
    'version': '0.2.0',
    'protocol': 1,
    'minManagerVersion': '0.2.0',
    'root': 'unused',
    'ios': copy.deepcopy(IOS_OBJECT),
    'platforms': {'windows-ios': copy.deepcopy(IOS_PLATFORM)},
}

IOS_FILE = 'fillwords-1.0.0-beta.1-windows-ios-x86_64.exe'


class IosManifestTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.dist = self.root / 'dist'
        self.dist.mkdir()
        for name, body in FILES.items():
            (self.dist / name).write_bytes(body)
        (self.dist / IOS_FILE).write_bytes(b'MZ windows ios binary')
        self.template = self.root / 'bot.json'

    def tearDown(self):
        self.tmp.cleanup()

    def build(self, template):
        self.template.write_text(json.dumps(template), encoding='utf-8')
        return rm.build(self.template, '1.0.0-beta.1', self.dist)

    def errors_after(self, template, mutate):
        data = copy.deepcopy(template)
        mutate(data)
        return rm.validate_manifest(data, template=True)

    # --- validate -------------------------------------------------------
    def test_multi_platform_manifest_with_ios_is_valid(self):
        self.assertEqual(rm.validate_manifest(MULTI_TEMPLATE, template=True), [])

    def test_ios_only_manifest_without_android_keys_is_valid(self):
        self.assertNotIn('package', IOS_ONLY_TEMPLATE)
        self.assertNotIn('versionCodes', IOS_ONLY_TEMPLATE)
        self.assertEqual(rm.validate_manifest(IOS_ONLY_TEMPLATE, template=True), [])

    def test_ios_only_manifest_still_validates_android_keys_when_given(self):
        def add_bad_android_keys(d):
            d['package'] = 'fillwords'
            d['versionCodes'] = [3, 2]

        errors = self.errors_after(IOS_ONLY_TEMPLATE, add_bad_android_keys)
        self.assertTrue(any(e.startswith('package') for e in errors), errors)
        self.assertTrue(any(e.startswith('versionCodes') for e in errors), errors)

        def add_good_android_keys(d):
            d['package'] = 'com.example.fillwords'
            d['versionCodes'] = [1, 2]

        self.assertEqual(self.errors_after(IOS_ONLY_TEMPLATE, add_good_android_keys), [])

    def test_rejects_windows_ios_without_ios_object(self):
        for template in (MULTI_TEMPLATE, IOS_ONLY_TEMPLATE):
            errors = self.errors_after(template, lambda d: d.pop('ios'))
            with self.subTest(platforms=sorted(template['platforms'])):
                self.assertTrue(any('ios: required when platforms include windows-ios' in e for e in errors), errors)

    def test_ios_object_is_validated_even_without_windows_ios(self):
        def add_bad_ios(d):
            d['ios'] = {'bundleId': 'fillwords', 'bundleVersions': []}

        errors = self.errors_after(TEMPLATE, add_bad_ios)
        self.assertTrue(any(e.startswith('ios.bundleId') for e in errors), errors)
        self.assertTrue(any(e.startswith('ios.bundleVersions') for e in errors), errors)
        self.assertEqual(self.errors_after(TEMPLATE, lambda d: d.update(ios=copy.deepcopy(IOS_OBJECT))), [])

    def test_rejects_bad_bundle_id(self):
        for bad in ('fillwords', 'com example.game', 'com.example.game!', 'com..game', '.com.game',
                    'com.game.', 'com.example.game\n', 'com.ex_ample.game', '', 42, None):
            def set_id(d, value=bad):
                d['ios']['bundleId'] = value

            errors = self.errors_after(MULTI_TEMPLATE, set_id)
            with self.subTest(bundle_id=bad):
                self.assertTrue(any(e.startswith('ios.bundleId') for e in errors), errors)
        for good in ('com.example.game', 'com.Example-Co.Game2', '1.2', 'a.b.c.d'):
            def set_good(d, value=good):
                d['ios']['bundleId'] = value

            with self.subTest(bundle_id=good):
                self.assertEqual(self.errors_after(MULTI_TEMPLATE, set_good), [])

    def test_rejects_bad_bundle_versions(self):
        cases = [
            None, 'not a list', [], [412], ['412', 413], [''], [' 412'], ['412 '],
            ['41\n2'], ['41\x7f2'], ['412', '412'], [None],
        ]
        for bad in cases:
            def set_versions(d, value=bad):
                d['ios']['bundleVersions'] = value

            errors = self.errors_after(MULTI_TEMPLATE, set_versions)
            with self.subTest(bundle_versions=bad):
                self.assertTrue(any(e.startswith('ios.bundleVersions') for e in errors), errors)
        missing = self.errors_after(MULTI_TEMPLATE, lambda d: d['ios'].pop('bundleVersions'))
        self.assertTrue(any(e.startswith('ios.bundleVersions') for e in missing), missing)

    def test_rejects_non_object_ios(self):
        for bad in ([], 'com.example.game', None):
            errors = self.errors_after(MULTI_TEMPLATE, lambda d, value=bad: d.update(ios=value))
            with self.subTest(ios=bad):
                self.assertTrue(any(e.startswith('ios:') for e in errors), errors)

    def test_rejects_android_platform_without_package_or_version_codes(self):
        for platform in ('windows-adb', 'android-local'):
            def ios_plus_android(d, platform=platform):
                d['platforms'][platform] = copy.deepcopy(MULTI_TEMPLATE['platforms'][platform])

            for key in ('package', 'versionCodes'):
                errors = self.errors_after(IOS_ONLY_TEMPLATE, ios_plus_android)
                self.assertTrue(any(e.startswith(key) for e in errors), errors)
                data = copy.deepcopy(MULTI_TEMPLATE)
                del data[key]
                with self.subTest(platform=platform, key=key):
                    self.assertTrue(any(e.startswith(key) for e in rm.validate_manifest(data, template=True)))

    def test_rejects_shells_on_windows_ios(self):
        errors = self.errors_after(MULTI_TEMPLATE, lambda d: d['platforms']['windows-ios'].update(shells=['direct']))
        self.assertTrue(any('platforms.windows-ios.shells: only allowed for android-local' in e for e in errors), errors)

    def test_windows_ios_entry_follows_platform_file_rules(self):
        cases = [
            ('file', '../evil.exe', '.file'),
            ('sha256', 'A' * 64, '.sha256'),
            ('size', -1, '.size'),
            ('arch', 'arm64', '.arch'),
            ('file', 'fillwords-0.2.0-windows-x86_64.exe', 'unique'),
            ('file', 'SHA256SUMS.txt', 'reserved'),
        ]
        for key, value, expected in cases:
            errors = self.errors_after(MULTI_TEMPLATE, lambda d, k=key, v=value: d['platforms']['windows-ios'].update({k: v}))
            with self.subTest(key=key, value=value):
                self.assertTrue(any(expected in e for e in errors), errors)

    def test_assets_may_target_windows_ios(self):
        def ios_asset(d):
            d['assets'][0]['platforms'] = ['windows-adb', 'android-local', 'windows-ios']

        self.assertEqual(self.errors_after(MULTI_TEMPLATE, ios_asset), [])

        def ios_only_asset(d):
            d['assets'] = [dict(TEMPLATE['assets'][0], platforms=['windows-adb'])]

        errors = self.errors_after(IOS_ONLY_TEMPLATE, ios_only_asset)
        self.assertTrue(any('.platforms' in e for e in errors), errors)

    def test_backward_compatible_with_existing_contract_rules(self):
        # Schema and protocol stay 1, the Android part is unchanged and still checked,
        # and unknown top-level keys are still accepted next to the new `ios` object.
        self.assertEqual(MULTI_TEMPLATE['schema'], rm.SCHEMA)
        self.assertEqual(MULTI_TEMPLATE['protocol'], rm.PROTOCOL)
        self.assertEqual(rm.SCHEMA, 1)
        self.assertEqual(rm.PROTOCOL, 1)
        self.assertEqual(rm.validate_manifest(TEMPLATE, template=True), [])
        android_only_view = copy.deepcopy(MULTI_TEMPLATE)
        del android_only_view['ios']
        del android_only_view['platforms']['windows-ios']
        self.assertEqual(rm.validate_manifest(android_only_view, template=True), [])
        for path, value, expected in [
            (('versionCodes',), [2, 1], 'versionCodes'),
            (('platforms', 'android-local', 'shells'), [], '.shells'),
            (('platforms', 'windows-adb', 'shells'), ['su'], 'only allowed for android-local'),
            (('schema',), 2, 'schema'),
        ]:
            data = copy.deepcopy(MULTI_TEMPLATE)
            node = data
            for key in path[:-1]:
                node = node[key]
            node[path[-1]] = value
            with self.subTest(path=path):
                self.assertTrue(any(expected in e for e in rm.validate_manifest(data, template=True)))

    # --- build and dist ---------------------------------------------------
    def test_multi_platform_build_then_validate_dist(self):
        data, errors = self.build(MULTI_TEMPLATE)
        self.assertEqual(errors, [])
        ios = data['platforms']['windows-ios']
        self.assertEqual(ios['file'], IOS_FILE)
        body = (self.dist / IOS_FILE).read_bytes()
        self.assertEqual(ios['sha256'], hashlib.sha256(body).hexdigest())
        self.assertEqual(ios['size'], len(body))
        self.assertEqual(data['ios'], IOS_OBJECT)
        written = json.loads((self.dist / 'bot.json').read_text(encoding='utf-8'))
        self.assertEqual(written, data)
        sums = (self.dist / 'SHA256SUMS.txt').read_text(encoding='utf-8').splitlines()
        self.assertEqual([line.split('  ', 1)[1] for line in sums], sorted(list(FILES) + [IOS_FILE, 'bot.json']))
        code, out, err = run_cli(['validate', str(self.dist / 'bot.json'), '--dist', str(self.dist)])
        self.assertEqual(code, 0, err)
        self.assertTrue(json.loads(out)['ok'])

    def test_ios_only_build_then_validate_dist(self):
        for name in FILES:
            (self.dist / name).unlink()
        data, errors = self.build(IOS_ONLY_TEMPLATE)
        self.assertEqual(errors, [])
        self.assertEqual(list(data['platforms']), ['windows-ios'])
        self.assertNotIn('package', data)
        sums = (self.dist / 'SHA256SUMS.txt').read_text(encoding='utf-8').splitlines()
        self.assertEqual([line.split('  ', 1)[1] for line in sums], sorted([IOS_FILE, 'bot.json']))
        code, out, err = run_cli(['validate', str(self.dist / 'bot.json'), '--dist', str(self.dist)])
        self.assertEqual(code, 0, err)
        self.assertTrue(json.loads(out)['ok'])

    def test_windows_ios_dist_detects_tampering_and_missing_file(self):
        data, errors = self.build(MULTI_TEMPLATE)
        self.assertEqual(errors, [])
        exe = self.dist / IOS_FILE
        exe.write_bytes(b'MZ windows ios binarY')
        errors = rm.verify_dist(data, self.dist)
        self.assertTrue(any('platforms.windows-ios' in e and 'sha256' in e for e in errors), errors)
        self.assertTrue(any('SHA256SUMS.txt: checksum mismatch' in e for e in errors), errors)
        exe.unlink()
        self.assertTrue(any('platforms.windows-ios' in e and 'missing' in e for e in rm.verify_dist(data, self.dist)))

    def test_build_reports_missing_windows_ios_file(self):
        (self.dist / IOS_FILE).unlink()
        _, errors = self.build(MULTI_TEMPLATE)
        self.assertTrue(any(f'{IOS_FILE} not found' in e for e in errors), errors)
        self.assertFalse((self.dist / 'bot.json').exists())

    def test_build_rejects_invalid_ios_template(self):
        bad = copy.deepcopy(MULTI_TEMPLATE)
        del bad['ios']
        _, errors = self.build(bad)
        self.assertTrue(errors and all(e.startswith('template: ') for e in errors), errors)
        self.assertTrue(any('ios: required' in e for e in errors), errors)


if __name__ == '__main__':
    unittest.main()
