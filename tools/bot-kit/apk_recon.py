#!/usr/bin/env python3
"""Read-only upfront APK recon helper for data/app/game/ (stdlib Python 3.9+)."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import sys
import zipfile

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_APK_DIR = "data/app/game"
MAX_SCAN_BYTES = 64 * 1024 * 1024

PLAINTEXT_EXTS = {".json", ".txt", ".csv", ".xml", ".sqlite", ".db", ".yaml", ".yml", ".tsv"}
PACKED_EXTS = {".unity3d", ".bundle", ".pak", ".pck", ".obb", ".assets"}

UI_KEYWORDS = (
    "Dialog",
    "Tutorial",
    "Unlock",
    "Offer",
    "Rate",
    "Popup",
    "Consent",
    "Onboarding",
)
def _symbol_re(keywords: tuple[str, ...]) -> re.Pattern[bytes]:
    return re.compile(
        rb"[A-Za-z_][A-Za-z0-9_./$]{1,80}(?:"
        + b"|".join(k.encode("ascii") for k in keywords)
        + rb")[A-Za-z0-9_./$]{0,40}"
    )


UI_SYMBOL_RE = _symbol_re(UI_KEYWORDS)

# Game mechanics/features worth inventorying before production surprises them
# (e.g. IL2CPP `MilestoneLevelMechanicController`, `DiamondLevelMechanicHelper`).
MECHANIC_KEYWORDS = (
    "Mechanic",
    "Milestone",
    "Booster",
    "Album",
    "Quest",
    "Challenge",
    "Tournament",
)
MECHANIC_SYMBOL_RE = _symbol_re(MECHANIC_KEYWORDS)

AD_SDK_SIGNATURES: dict[str, tuple[bytes, ...]] = {
    "admob_google": (b"com/google/android/gms/ads", b"com.google.android.gms.ads"),
    "applovin": (b"com/applovin/", b"com.applovin."),
    "unity_ads": (b"com/unity3d/ads", b"com/unity3d/services/ads", b"com.unity3d.ads"),
    "ironsource": (b"com/ironsource/mediationsdk", b"com.ironsource.mediationsdk"),
    "yandex_ads": (b"com/yandex/mobile/ads", b"com.yandex.mobile.ads"),
    "vungle_liftoff": (b"com/vungle/ads", b"com.vungle.ads"),
    "mintegral": (b"com/mbridge/msdk", b"com.mbridge.msdk"),
    "pangle": (b"com/bytedance/sdk/openadsdk", b"com.bytedance.sdk.openadsdk"),
    "chartboost": (b"com/chartboost/sdk", b"com.chartboost.sdk"),
    "meta_audience": (b"com/facebook/ads", b"com.facebook.ads"),
    "fyber_dt": (b"com/fyber/inneractive", b"com.fyber.inneractive"),
    "inmobi": (b"com/inmobi/ads", b"com.inmobi.ads"),
}


def safe_path(root: Path, rel: str) -> Path:
    path = root
    for part in Path(rel).parts:
        if part in ("..", ".") or Path(part).is_absolute():
            raise ValueError(f"Unsafe relative path: {rel!r}")
        path = path / part
        if path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction()):
            raise ValueError(f"Link/junction refused: {path.relative_to(root)}")
        if not path.resolve().is_relative_to(root.resolve()):
            raise ValueError(f"Path escapes workspace root: {rel!r}")
    return path


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _detect_engines(names: list[str]) -> list[str]:
    engines: set[str] = set()
    has_dex = False
    for name in names:
        lower = name.lower()
        if lower.endswith("libil2cpp.so") or lower.endswith("global-metadata.dat"):
            engines.add("unity_il2cpp")
        elif "libmono" in lower or (lower.startswith("assets/bin/data/managed/") and lower.endswith(".dll")):
            engines.add("unity_mono")
        elif lower.endswith("libunity.so"):
            engines.add("unity")
        elif "libgodot" in lower:
            engines.add("godot")
        elif lower.endswith("libue4.so") or lower.endswith("libunreal.so"):
            engines.add("unreal")
        elif "libcocos" in lower:
            engines.add("cocos")
        elif re.fullmatch(r"classes\d*\.dex", lower):
            has_dex = True
    if "unity_il2cpp" in engines or "unity_mono" in engines:
        engines.discard("unity")
    if not engines and has_dex:
        engines.add("native_android")
    return sorted(engines)


def _collect_symbols(data: bytes, pattern: re.Pattern[bytes], out: set[str], max_symbols: int) -> None:
    if len(out) >= max_symbols:
        return
    for match in pattern.finditer(data):
        sym = match.group(0).decode("ascii", errors="ignore").strip("./$")
        if len(sym) >= 4:
            out.add(sym)
            if len(out) >= max_symbols:
                break


def _scan_blob(
    data: bytes,
    ui_symbols: set[str],
    ad_sdks: set[str],
    max_symbols: int,
    mechanic_symbols: set[str] | None = None,
) -> None:
    for sdk, markers in AD_SDK_SIGNATURES.items():
        if sdk not in ad_sdks and any(m in data for m in markers):
            ad_sdks.add(sdk)
    _collect_symbols(data, UI_SYMBOL_RE, ui_symbols, max_symbols)
    if mechanic_symbols is not None:
        _collect_symbols(data, MECHANIC_SYMBOL_RE, mechanic_symbols, max_symbols)


def recon_apk(apk_path: Path, rel_path: str, symbol_limit: int = 60, asset_limit: int = 20) -> dict[str, object]:
    abis: set[str] = set()
    plaintext_assets: list[str] = []
    packed_assets: list[str] = []
    unityfs_headers: list[str] = []
    ui_symbols: set[str] = set()
    mechanic_symbols: set[str] = set()
    ad_sdks: set[str] = set()
    warnings: list[str] = []

    with zipfile.ZipFile(apk_path, "r") as zf:
        infos = zf.infolist()
        names = [info.filename for info in infos]
        engines = _detect_engines(names)

        for info in infos:
            name = info.filename
            lower = name.lower()
            parts = name.split("/")
            if len(parts) >= 3 and parts[0] == "lib" and parts[1]:
                abis.add(parts[1])

            if lower.startswith(("assets/", "res/raw/")) and not name.endswith("/"):
                ext = Path(lower).suffix
                if ext in PLAINTEXT_EXTS:
                    plaintext_assets.append(name)
                elif ext in PACKED_EXTS or lower.endswith("data.unity3d"):
                    packed_assets.append(name)
                # Peek first 8 bytes for UnityFS magic without decrypting anything
                if len(unityfs_headers) < asset_limit and info.file_size >= 7:
                    try:
                        with zf.open(info, "r") as member:
                            head = member.read(8)
                        if head.startswith(b"UnityFS"):
                            unityfs_headers.append(name)
                    except (zipfile.BadZipFile, OSError):
                        pass

            is_metadata = lower.endswith("global-metadata.dat")
            is_dex = bool(re.fullmatch(r"classes\d*\.dex", lower))
            if is_metadata or is_dex:
                if info.file_size > MAX_SCAN_BYTES:
                    warnings.append(f"Skipped {name} ({info.file_size} bytes > {MAX_SCAN_BYTES} limit)")
                    continue
                try:
                    data = zf.read(info)
                    _scan_blob(data, ui_symbols, ad_sdks, max_symbols=symbol_limit * 4,
                               mechanic_symbols=mechanic_symbols)
                except (zipfile.BadZipFile, OSError) as exc:
                    warnings.append(f"Failed reading {name}: {exc}")

    sorted_symbols = sorted(ui_symbols)
    sorted_mechanics = sorted(mechanic_symbols)
    return {
        "apk": rel_path,
        "sha256": sha256_file(apk_path),
        "bytes": apk_path.stat().st_size,
        "engines": engines,
        "abis": sorted(abis),
        "assets": {
            "plaintext_count": len(plaintext_assets),
            "plaintext_samples": sorted(plaintext_assets)[:asset_limit],
            "packed_count": len(packed_assets),
            "packed_samples": sorted(packed_assets)[:asset_limit],
            "unityfs_count": len(unityfs_headers),
            "unityfs_samples": sorted(unityfs_headers)[:asset_limit],
        },
        "ad_sdks": sorted(ad_sdks),
        "ui_symbol_count": len(sorted_symbols),
        "ui_symbols": sorted_symbols[:symbol_limit],
        "mechanic_symbol_count": len(sorted_mechanics),
        "mechanic_symbols": sorted_mechanics[:symbol_limit],
        "warnings": warnings,
    }


def recon_directory(root: Path, rel_dir: str = DEFAULT_APK_DIR, symbol_limit: int = 60, asset_limit: int = 20) -> dict[str, object]:
    apk_dir = safe_path(root, rel_dir)
    if not apk_dir.exists():
        return {"dir": rel_dir, "status": "missing", "apk_count": 0, "apks": []}
    if not apk_dir.is_dir():
        raise ValueError(f"Not a directory: {rel_dir}")

    apk_files = sorted(
        p for p in apk_dir.rglob("*.apk") if p.is_file() and not p.is_symlink()
    )
    results = []
    for apk in apk_files:
        rel = apk.relative_to(root).as_posix()
        safe_path(root, rel)
        results.append(recon_apk(apk, rel, symbol_limit=symbol_limit, asset_limit=asset_limit))

    all_engines = sorted({e for r in results for e in r["engines"]})
    all_abis = sorted({a for r in results for a in r["abis"]})
    all_ads = sorted({s for r in results for s in r["ad_sdks"]})
    return {
        "dir": rel_dir,
        "status": "present" if results else "empty",
        "apk_count": len(results),
        "summary": {
            "engines": all_engines,
            "abis": all_abis,
            "ad_sdks": all_ads,
        },
        "apks": results,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT, help="Workspace root (default: kit root)")
    parser.add_argument("--dir", default=DEFAULT_APK_DIR, help="Workspace-relative APK directory")
    parser.add_argument("--symbol-limit", type=int, default=60, help="Max UI symbols returned per APK")
    parser.add_argument("--asset-limit", type=int, default=20, help="Max sample asset paths returned per category")
    args = parser.parse_args()
    if not 1 <= args.symbol_limit <= 500:
        parser.error("--symbol-limit must be 1..500")
    if not 1 <= args.asset_limit <= 200:
        parser.error("--asset-limit must be 1..200")
    try:
        report = recon_directory(
            args.root.resolve(),
            rel_dir=args.dir,
            symbol_limit=args.symbol_limit,
            asset_limit=args.asset_limit,
        )
        print(json.dumps(report, indent=2, ensure_ascii=True))
        return 0
    except (OSError, ValueError, zipfile.BadZipFile) as exc:
        print(f"APK recon failed: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
