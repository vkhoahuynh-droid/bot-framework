#!/usr/bin/env python3
"""Local read-only input inventory; explicit snapshot for later comparison (Python 3.9+)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
GROUPS = ("data/app/game", "data/data/game")
CACHE = Path("artifacts/.bot-kit-cache/inventory.json")


def safe_path(root, rel):
    path = root
    for part in Path(rel).parts:
        if part in ("..", ".") or Path(part).is_absolute():
            raise ValueError("Unsafe relative path")
        path = path / part
        if path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction()):
            raise ValueError("Link/junction refused: " + str(path.relative_to(root)))
        if not path.resolve().is_relative_to(root):
            raise ValueError("Path escapes project")
    return path


def stamp(info):
    return [info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_ino, info.st_dev]


def digest(path):
    before = path.stat()
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    after = path.stat()
    if stamp(before) != stamp(after):
        raise OSError("File changed during hashing; use a stable local export")
    return {"sha256": h.hexdigest(), "bytes": after.st_size, "stamp": stamp(after)}


def inventory(root, baseline=None):
    result = {"schema": 2, "groups": {}, "files": {}, "issues": []}
    for group in GROUPS:
        count = 0
        try:
            folder = safe_path(root, group)
            if not folder.exists():
                result["groups"][group] = "missing"
                continue
            if not folder.is_dir():
                raise ValueError("Input is not a directory")
            def onerror(error):
                result["issues"].append({"path": group, "reason": str(error)})
            for directory, dirs, files in os.walk(folder, followlinks=False, onerror=onerror):
                for name in sorted(dirs):
                    child = Path(directory) / name
                    rel = child.relative_to(root).as_posix()
                    try:
                        safe_path(root, rel)
                    except (OSError, ValueError) as e:
                        dirs.remove(name)
                        result["issues"].append({"path": rel, "reason": str(e)})
                for name in sorted(files):
                    child = Path(directory) / name
                    rel = child.relative_to(root).as_posix()
                    try:
                        safe_path(root, rel)
                        if not stat.S_ISREG(child.stat().st_mode):
                            raise ValueError("Not a regular file")
                        info = child.stat()
                        prior = (baseline or {}).get("files", {}).get(rel, {})
                        if prior.get("stamp") == stamp(info):
                            result["files"][rel] = prior.copy()
                        else:
                            result["files"][rel] = digest(child)
                        count += 1
                    except (OSError, ValueError) as e:
                        result["issues"].append({"path": rel, "reason": str(e)})
            result["groups"][group] = "present" if count else "empty"
        except (OSError, ValueError) as e:
            result["groups"][group] = "unavailable"
            result["issues"].append({"path": group, "reason": str(e)})
    result["issues"].sort(key=lambda i: (i["path"], i["reason"]))
    return result


def content(record):
    return {"sha256": record["sha256"], "bytes": record["bytes"]}


def fingerprint(inv):
    # Preserve schema-1 fingerprint compatibility; metadata is only a fast hint.
    identity = {**inv, "schema": 1,
                "files": {p: content(r) for p, r in inv["files"].items()}}
    return hashlib.sha256(json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def load(root):
    target = safe_path(root, CACHE)
    if not target.exists():
        return None
    old = json.loads(target.read_text(encoding="utf-8"))
    if not isinstance(old, dict) or old.get("schema") not in (1, 2):
        raise ValueError("Unsupported snapshot schema")
    if not isinstance(old.get("files"), dict) or not isinstance(old.get("groups"), dict) or old.get("issues") != []:
        raise ValueError("Invalid or incomplete snapshot")
    for path, record in old["files"].items():
        if not isinstance(path, str) or not any(path.startswith(g + "/") for g in GROUPS):
            raise ValueError("Invalid snapshot path")
        if not isinstance(record, dict) or not isinstance(record.get("sha256"), str) or len(record["sha256"]) != 64 or any(c not in "0123456789abcdef" for c in record["sha256"]):
            raise ValueError("Invalid snapshot digest")
        if type(record.get("bytes")) is not int or record["bytes"] < 0:
            raise ValueError("Invalid snapshot size")
        if "stamp" in record and (not isinstance(record["stamp"], list) or len(record["stamp"]) != 5 or any(type(v) is not int for v in record["stamp"]) or record["stamp"][0] != record["bytes"]):
            raise ValueError("Invalid snapshot metadata")
    return old


def compare(old, new):
    a, b = old["files"], new["files"]
    return {"added": sorted(b.keys() - a.keys()), "removed": sorted(a.keys() - b.keys()),
            "changed": sorted(p for p in a.keys() & b.keys() if content(a[p]) != content(b[p])),
            "unchanged_count": sum(content(a[p]) == content(b[p]) for p in a.keys() & b.keys()),
            "group_changes": {g: [old["groups"].get(g), new["groups"].get(g)] for g in GROUPS if old["groups"].get(g) != new["groups"].get(g)}}


def save(root, inv):
    target = safe_path(root, CACHE)
    target.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=target.parent, delete=False) as out:
        temp = Path(out.name)
        json.dump(inv, out, indent=2, sort_keys=True)
        out.write("\n")
    try:
        os.replace(temp, target)
    finally:
        temp.unlink(missing_ok=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("command", choices=("inventory", "status", "snapshot"))
    p.add_argument("--fast", action="store_true", help="Metadata-assisted status only; not content verification")
    p.add_argument("--expect", help="Required for snapshot: fingerprint from inventory/status before analysis")
    p.add_argument("--limit", type=int, default=20, help="Maximum entries per output list (default 20)")
    p.add_argument("--offset", type=int, default=0, help="Start offset in output lists")
    args = p.parse_args()
    if args.offset < 0:
        p.error("--offset must be nonnegative")
    if not 1 <= args.limit <= 200:
        p.error("--limit must be 1..200")
    if args.fast and args.command != "status":
        p.error("--fast is only allowed for status; snapshots and inventory always hash bytes")
    try:
        old = load(ROOT) if args.command == "status" else None
        inv = inventory(ROOT, old if args.fast else None)
        key = fingerprint(inv)
        summary = {"fingerprint": key, "verification": "metadata_assisted_not_verified" if args.fast else "full_sha256", "groups": inv["groups"], "file_count": len(inv["files"]), "offset": args.offset, "limit": args.limit,
                   "issue_count": len(inv["issues"]), "issues": inv["issues"][args.offset:args.offset + args.limit]}
        if args.command == "inventory":
            summary["files"] = [{"path": k, **content(v)} for k, v in sorted(inv["files"].items())[args.offset:args.offset + args.limit]]
            summary["files_omitted"] = max(0, len(inv["files"]) - args.offset - args.limit)
        elif args.command == "status":
            if old is None:
                summary["status"] = "no_baseline"
            else:
                changes = compare(old, inv)
                summary["status"] = "incomplete" if inv["issues"] else (("likely_unchanged" if args.fast else "unchanged") if fingerprint(old) == key else "changed")
                for name in ("added", "removed", "changed"):
                    summary[name + "_count"] = len(changes[name])
                    changes[name] = changes[name][args.offset:args.offset + args.limit]
                summary.update(changes)
        else:
            if not args.expect or args.expect != key or inv["issues"]:
                raise ValueError("Snapshot refused: expected fingerprint must match a complete current inventory")
            save(ROOT, inv)
            summary["status"] = "snapshot_saved_not_verified"
        print(json.dumps(summary, indent=2, ensure_ascii=True))
        return 2 if inv["issues"] else 0
    except (OSError, ValueError, KeyError, TypeError) as e:
        print("Cache operation failed: " + str(e), file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
