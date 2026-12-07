#!/usr/bin/env python3
"""Build and validate release `bot.json` manifests (protocols/bot-contract.md, schema 1).

  build     Finalize a template manifest for one release: set `version`, version the file
            names, fill `sha256`/`size` from the files in --dist, write `bot.json` and
            `SHA256SUMS.txt` (sha256sum format) into --dist, then validate the result.
  validate  Check a manifest against the contract. With --dist, also check every listed file's
            size and SHA-256 (and SHA256SUMS.txt when present). With --template, zero
            checksums and sizes are accepted (the source manifest before CI fills them).

Zero dependencies. Exit codes: 0 ok, 1 invalid manifest or files, 2 usage or I/O error.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

SCHEMA = 1
PROTOCOL = 1
PLATFORMS = {'windows-adb', 'android-local', 'windows-ios'}
# Platforms that reach the game through Android, so the manifest needs `package` and `versionCodes`.
ANDROID_PLATFORMS = {'windows-adb', 'android-local'}
# Platforms that reach the game through iOS, so the manifest needs the `ios` object.
IOS_PLATFORMS = {'windows-ios'}
ROOT_VALUES = {'optional', 'required', 'unused'}
ARCHES = {'x86_64', 'aarch64'}
SHELLS = {'su', 'shizuku', 'direct'}
SUMS_FILE = 'SHA256SUMS.txt'
MANIFEST_FILE = 'bot.json'
ZERO_SHA = '0' * 64

SEMVER_RE = re.compile(
    r'^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)'
    r'(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?'
    r'(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$'
)
NAME_RE = re.compile(r'^[a-z0-9-]+$')
PACKAGE_RE = re.compile(r'^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$')
# Apple bundle identifier: reverse-DNS, at least two segments. Used with fullmatch (no trailing newline).
BUNDLE_ID_RE = re.compile(r'[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+')
SHA_RE = re.compile(r'^[0-9a-f]{64}$')
FLAG_RE = re.compile(r'^--[a-z0-9][a-z0-9-]*$')


class ManifestError(Exception):
    """Raised for unusable input (bad arguments, missing files, unreadable JSON)."""


def is_semver(value):
    return isinstance(value, str) and SEMVER_RE.match(value) is not None


def is_prerelease(version):
    """True for a SemVer pre-release such as `1.4.1-beta.2` (published as a beta release)."""
    m = SEMVER_RE.match(version or '')
    return bool(m and m.group(4))


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def safe_file_name(name):
    """A bare release asset name: no directories, no traversal, no control characters."""
    return (
        isinstance(name, str)
        and name not in ('', '.', '..')
        and '/' not in name
        and '\\' not in name
        and '..' not in name
        and ':' not in name
        and all(ord(c) >= 32 for c in name)
        and name.strip() == name
    )


def _check_file_entry(where, entry, errors, template):
    if not isinstance(entry, dict):
        errors.append(f'{where}: must be an object')
        return
    if not safe_file_name(entry.get('file')):
        errors.append(f'{where}.file: must be a bare file name without "/", "\\" or ".." (got {entry.get("file")!r})')
    sha = entry.get('sha256')
    if not isinstance(sha, str) or not SHA_RE.match(sha):
        errors.append(f'{where}.sha256: must be 64 lowercase hex characters')
    elif sha == ZERO_SHA and not template:
        errors.append(f'{where}.sha256: placeholder checksum (all zeros) in a release manifest')
    size = entry.get('size')
    if not _is_int(size) or size < 0 or (size == 0 and not template):
        errors.append(f'{where}.size: must be a positive integer (got {size!r})')


def _is_plain_string(value):
    """Non-empty, no surrounding whitespace, no control characters."""
    return (
        isinstance(value, str)
        and value != ''
        and value.strip() == value
        and all(ord(c) >= 32 and ord(c) != 127 for c in value)
    )


def _check_ios(ios, errors):
    if not isinstance(ios, dict):
        errors.append('ios: must be an object with bundleId and bundleVersions')
        return
    bundle_id = ios.get('bundleId')
    if not isinstance(bundle_id, str) or BUNDLE_ID_RE.fullmatch(bundle_id) is None:
        errors.append(f'ios.bundleId: must be a reverse-DNS bundle identifier such as com.example.game (got {bundle_id!r})')
    versions = ios.get('bundleVersions')
    if not isinstance(versions, list) or not versions:
        errors.append('ios.bundleVersions: must be a non-empty list of CFBundleVersion strings')
    elif not all(_is_plain_string(v) for v in versions):
        errors.append('ios.bundleVersions: every entry must be a non-empty string without surrounding whitespace or control characters')
    elif len(set(versions)) != len(versions):
        errors.append('ios.bundleVersions: entries must be distinct')


def validate_manifest(data, template=False):
    """Return a list of contract violations (empty when the manifest is valid)."""
    errors = []
    if not isinstance(data, dict):
        return ['manifest: must be a JSON object']
    platforms = data.get('platforms')
    platform_keys = set(platforms) if isinstance(platforms, dict) else set()
    needs_android = bool(platform_keys & ANDROID_PLATFORMS)
    needs_ios = bool(platform_keys & IOS_PLATFORMS)
    if data.get('schema') != SCHEMA or not _is_int(data.get('schema')):
        errors.append(f'schema: must be {SCHEMA} (got {data.get("schema")!r})')
    if data.get('protocol') != PROTOCOL or not _is_int(data.get('protocol')):
        errors.append(f'protocol: must be {PROTOCOL} (got {data.get("protocol")!r})')
    if not isinstance(data.get('name'), str) or not NAME_RE.match(data['name']):
        errors.append('name: must match [a-z0-9-]+')
    if not is_semver(data.get('version')):
        errors.append(f'version: must be SemVer MAJOR.MINOR.PATCH[-pre] (got {data.get("version")!r})')
    if not is_semver(data.get('minManagerVersion')):
        errors.append('minManagerVersion: must be SemVer')
    # `package` and `versionCodes` are required for Android platforms, optional (but still
    # validated when given) on an iOS-only manifest.
    if 'package' in data or needs_android:
        if not isinstance(data.get('package'), str) or not PACKAGE_RE.match(data['package']):
            errors.append('package: must be an Android package name such as com.example.game')

    if 'versionCodes' in data or needs_android:
        codes = data.get('versionCodes')
        if not isinstance(codes, list) or not codes:
            errors.append('versionCodes: must be a non-empty list')
        elif not all(_is_int(c) and c > 0 for c in codes):
            errors.append('versionCodes: every entry must be a positive integer')
        elif any(a >= b for a, b in zip(codes, codes[1:])):
            errors.append('versionCodes: must be strictly ascending (sorted, no duplicates)')

    if 'ios' in data:
        _check_ios(data['ios'], errors)
    elif needs_ios:
        errors.append('ios: required when platforms include windows-ios')

    if data.get('root') not in ROOT_VALUES:
        errors.append(f'root: must be one of {sorted(ROOT_VALUES)} (got {data.get("root")!r})')

    if not isinstance(platforms, dict) or not platforms:
        errors.append('platforms: must be a non-empty object')
    else:
        for key, entry in platforms.items():
            where = f'platforms.{key}'
            if key not in PLATFORMS:
                errors.append(f'{where}: unknown platform (allowed: {sorted(PLATFORMS)})')
                continue
            _check_file_entry(where, entry, errors, template)
            if not isinstance(entry, dict):
                continue
            if entry.get('arch') not in ARCHES:
                errors.append(f'{where}.arch: must be one of {sorted(ARCHES)}')
            shells = entry.get('shells')
            if key == 'android-local':
                if (
                    not isinstance(shells, list)
                    or not shells
                    or not all(s in SHELLS for s in shells)
                    or len(set(shells)) != len(shells)
                ):
                    errors.append(f'{where}.shells: must be a non-empty list of distinct {sorted(SHELLS)}')
            elif shells is not None:
                errors.append(f'{where}.shells: only allowed for android-local')

    assets = data.get('assets', [])
    if not isinstance(assets, list):
        errors.append('assets: must be a list')
        assets = []
    asset_names = set()
    for i, asset in enumerate(assets):
        where = f'assets[{i}]'
        _check_file_entry(where, asset, errors, template)
        if not isinstance(asset, dict):
            continue
        name = asset.get('name')
        if not isinstance(name, str) or not NAME_RE.match(name):
            errors.append(f'{where}.name: must match [a-z0-9-]+')
        elif name in asset_names:
            errors.append(f'{where}.name: duplicate asset name {name!r}')
        else:
            asset_names.add(name)
        plats = asset.get('platforms')
        if not isinstance(plats, list) or not plats or not all(p in platform_keys for p in plats):
            errors.append(f'{where}.platforms: must be a non-empty list of this manifest\'s platforms')
        if not isinstance(asset.get('arg'), str) or not FLAG_RE.match(asset['arg']):
            errors.append(f'{where}.arg: must be a long flag such as --injector-jar')

    files = [e.get('file') for e in list((platforms or {}).values()) + assets if isinstance(e, dict)]
    dupes = sorted({f for f in files if isinstance(f, str) and files.count(f) > 1})
    if dupes:
        errors.append(f'file names must be unique across platforms and assets: {dupes}')
    if MANIFEST_FILE in files or SUMS_FILE in files:
        errors.append(f'{MANIFEST_FILE} and {SUMS_FILE} are reserved release file names')
    return errors


def file_entries(data):
    """(label, entry) for every downloadable file the manifest lists."""
    out = [(f'platforms.{k}', v) for k, v in (data.get('platforms') or {}).items() if isinstance(v, dict)]
    out += [(f'assets[{i}]', a) for i, a in enumerate(data.get('assets') or []) if isinstance(a, dict)]
    return out


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


def parse_sums(text):
    """Parse sha256sum output (`<sha>  <name>` or `<sha> *<name>`) into {name: sha}."""
    sums = {}
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        sha, _, name = line.partition(' ')
        sums[name.lstrip(' *')] = sha.lower()
    return sums


def verify_dist(data, dist):
    """Check every listed file in `dist` against its manifest size and SHA-256."""
    errors = []
    dist = Path(dist)
    for label, entry in file_entries(data):
        name = entry.get('file')
        if not safe_file_name(name):
            continue
        path = dist / name
        if not path.is_file():
            errors.append(f'{label}: {name} is missing from {dist}')
            continue
        size = path.stat().st_size
        if size != entry.get('size'):
            errors.append(f'{label}: {name} is {size} bytes, manifest says {entry.get("size")}')
        sha = sha256_file(path)
        if sha != entry.get('sha256'):
            errors.append(f'{label}: {name} sha256 {sha} does not match the manifest')
    sums_path = dist / SUMS_FILE
    if sums_path.is_file():
        for name, sha in parse_sums(sums_path.read_text(encoding='utf-8')).items():
            if not safe_file_name(name) or not (dist / name).is_file():
                errors.append(f'{SUMS_FILE}: lists missing file {name!r}')
            elif sha256_file(dist / name) != sha:
                errors.append(f'{SUMS_FILE}: checksum mismatch for {name}')
    return errors


def versioned_name(name, old_version, new_version):
    """`{version}` placeholders and the template's own version become the release version."""
    name = name.replace('{version}', new_version)
    if old_version and old_version != new_version:
        name = name.replace(old_version, new_version)
    return name


def load_json(path):
    try:
        return json.loads(Path(path).read_text(encoding='utf-8-sig'))
    except FileNotFoundError as e:
        raise ManifestError(f'{path}: not found') from e
    except (OSError, ValueError) as e:
        raise ManifestError(f'{path}: cannot read JSON: {e}') from e


def write_text_atomic(path, text):
    path = Path(path)
    tmp = path.with_name(path.name + '.tmp')
    tmp.write_bytes(text.encode('utf-8'))
    tmp.replace(path)


def build(template_path, version, dist, out=None, sums=None):
    """Finalize the template manifest for `version` using the files in `dist`.

    Returns (manifest, errors). Writes the outputs only when there are no errors.
    """
    if not is_semver(version):
        raise ManifestError(f'--version must be SemVer (got {version!r})')
    dist = Path(dist)
    if not dist.is_dir():
        raise ManifestError(f'--dist {dist} is not a directory')
    data = load_json(template_path)
    if not isinstance(data, dict):
        raise ManifestError(f'{template_path}: manifest must be a JSON object')
    template_errors = validate_manifest(data, template=True)
    if template_errors:
        return data, [f'template: {e}' for e in template_errors]

    old_version = data.get('version')
    data['version'] = version
    errors = []
    for label, entry in file_entries(data):
        name = versioned_name(entry['file'], old_version, version)
        entry['file'] = name
        path = dist / name
        if not safe_file_name(name) or not path.is_file():
            errors.append(f'{label}: {name} not found in {dist}')
            continue
        entry['sha256'] = sha256_file(path)
        entry['size'] = path.stat().st_size
    if errors:
        return data, errors
    errors = validate_manifest(data) + verify_dist(data, dist)
    if errors:
        return data, errors

    out = Path(out) if out else dist / MANIFEST_FILE
    sums = Path(sums) if sums else dist / SUMS_FILE
    write_text_atomic(out, json.dumps(data, indent=2) + '\n')
    lines = {entry['file']: entry['sha256'] for _, entry in file_entries(data)}
    if out.parent.resolve() == dist.resolve():
        lines[out.name] = sha256_file(out)
    write_text_atomic(sums, ''.join(f'{sha}  {name}\n' for name, sha in sorted(lines.items())))
    return data, []


def _report(ok, payload, errors):
    for e in errors:
        print(f'error: {e}', file=sys.stderr)
    payload['ok'] = ok
    if errors:
        payload['errors'] = errors
    print(json.dumps(payload, indent=2))
    return 0 if ok else 1


def main(argv=None):
    parser = argparse.ArgumentParser(description='Build and validate bot.json release manifests (bot contract v1).')
    sub = parser.add_subparsers(dest='command', required=True)
    b = sub.add_parser('build', help='Finalize a template manifest from the files in --dist.')
    b.add_argument('--manifest', default=MANIFEST_FILE, help='Template bot.json (default: ./bot.json).')
    b.add_argument('--version', required=True, help='Release version (SemVer, e.g. 1.4.1-beta.2).')
    b.add_argument('--dist', required=True, help='Directory holding the release files.')
    b.add_argument('--out', help='Output manifest path (default: <dist>/bot.json).')
    b.add_argument('--sums', help=f'Checksum file path (default: <dist>/{SUMS_FILE}).')
    v = sub.add_parser('validate', help='Validate a manifest against the bot contract.')
    v.add_argument('manifest', nargs='?', default=MANIFEST_FILE, help='bot.json to check (default: ./bot.json).')
    v.add_argument('--dist', help='Also verify every file size and SHA-256 in this directory.')
    v.add_argument('--template', action='store_true', help='Accept zero sha256/size placeholders (source manifest).')
    args = parser.parse_args(argv)

    try:
        if args.command == 'build':
            data, errors = build(args.manifest, args.version, args.dist, args.out, args.sums)
            files = [e['file'] for _, e in file_entries(data)]
            payload = {
                'command': 'build',
                'version': data.get('version'),
                'prerelease': is_prerelease(data.get('version')),
                'files': files,
            }
            return _report(not errors, payload, errors)
        data = load_json(args.manifest)
        errors = validate_manifest(data, template=args.template)
        if args.dist and not errors:
            errors = verify_dist(data, args.dist)
        payload = {'command': 'validate', 'manifest': str(args.manifest)}
        if isinstance(data, dict):
            payload['version'] = data.get('version')
        return _report(not errors, payload, errors)
    except ManifestError as e:
        print(f'error: {e}', file=sys.stderr)
        return 2


if __name__ == '__main__':
    sys.exit(main())
