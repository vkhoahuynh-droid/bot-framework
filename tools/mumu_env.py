#!/usr/bin/env python3
"""Manage the dedicated MuMu Player 12 test instance for Bot Framework."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import time

DEFAULT_MUMU_SHELL = Path(
    os.environ.get(
        "MUMU_SHELL_DIR",
        r"C:\Program Files\Netease\MuMuPlayerGlobal-12.0\shell",
    )
)
DEFAULT_PLAYER_NAME = "Bot-Framework-Test"
DEFAULT_PLAYER_INDEX = 3


def _run(cmd: list[str], check: bool = False) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, text=True, capture_output=True, check=check)


def _manager_exe(shell_dir: Path) -> Path:
    exe = shell_dir / "MuMuManager.exe"
    if not exe.exists():
        raise FileNotFoundError(f"MuMuManager.exe not found at {exe}")
    return exe


def _adb_exe(shell_dir: Path) -> Path:
    exe = shell_dir / "adb.exe"
    if not exe.exists():
        raise FileNotFoundError(f"adb.exe not found at {exe}")
    return exe


def _get_player_indices(manager: Path) -> list[int]:
    res = _run([str(manager), "api", "get_player_list"])
    for line in res.stdout.splitlines():
        if "get player list:" in line:
            start = line.find("[")
            end = line.find("]")
            if start != -1 and end != -1:
                items = [x.strip() for x in line[start + 1 : end].split(",") if x.strip()]
                return [int(x) for x in items]
    return []


def resolve_player_index(
    manager: Path, index: int | None, name: str
) -> int:
    if index is not None:
        return index
    indices = _get_player_indices(manager)
    for idx in indices:
        res = _run([str(manager), "setting", "-v", str(idx), "get_key", "player_name"])
        if res.stdout.strip() == name:
            return idx
    raise RuntimeError(f"MuMu player {name!r} not found (available indices: {indices}). Pass --index explicitly.")


def get_adb_target(shell_dir: Path, manager: Path, index: int) -> str | None:
    res = _run([str(manager), "adb", "-v", str(index)])
    for line in res.stdout.splitlines():
        line = line.strip()
        if line.isdigit():
            return f"127.0.0.1:{line}"
        if ":" in line and line.replace(".", "").replace(":", "").isdigit():
            return line
    vm_cfg = shell_dir.parent / "vms" / f"MuMuPlayerGlobal-12.0-{index}" / "configs" / "vm_config.json"
    if vm_cfg.exists():
        try:
            data = json.loads(vm_cfg.read_text(encoding="utf-8"))
            port = data.get("vm", {}).get("nat", {}).get("port_forward", {}).get("adb", {}).get("host_port")
            if port:
                return f"127.0.0.1:{port}"
        except (OSError, json.JSONDecodeError):
            pass
    return None


def cmd_status(shell_dir: Path, index: int) -> int:
    manager = _manager_exe(shell_dir)
    state = _run([str(manager), "api", "-v", str(index), "player_state"])
    settings = _run(
        [
            str(manager),
            "setting",
            "-v",
            str(index),
            "get_keys",
            "player_name,vm_cpu,vm_mem,resolution_width,resolution_height,resolution_dpi,renderer_mode,performance_mode",
        ]
    )
    adb_target = get_adb_target(shell_dir, manager, index)
    info: dict[str, object] = {
        "index": index,
        "adb_target": adb_target,
        "running": "player not running" not in state.stdout.lower() and state.returncode == 0,
        "state_raw": state.stdout.strip(),
    }
    for line in settings.stdout.splitlines():
        line = line.strip()
        if line.startswith("{") and line.endswith("}"):
            try:
                info["settings"] = json.loads(line)
            except json.JSONDecodeError:
                info["settings_raw"] = line
            break
    print(json.dumps(info, indent=2))
    return 0


def cmd_start(shell_dir: Path, index: int, timeout: int) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    popen_kwargs: dict[str, object] = {}
    if os.name == "nt":
        popen_kwargs["creationflags"] = (
            subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
        )
    launch = subprocess.run(
        [str(manager), "api", "-v", str(index), "launch_player"],
        text=True,
        capture_output=True,
        **popen_kwargs,
    )
    if launch.returncode != 0:
        print(launch.stdout or launch.stderr, file=sys.stderr)
        return launch.returncode

    deadline = time.monotonic() + timeout
    target: str | None = None
    while time.monotonic() < deadline:
        target = get_adb_target(shell_dir, manager, index)
        if target:
            _run([str(adb), "connect", target])
            boot = _run([str(adb), "-s", target, "shell", "getprop", "sys.boot_completed"])
            if boot.returncode == 0 and boot.stdout.strip() == "1":
                print(json.dumps({"status": "ready", "index": index, "adb_target": target}))
                return 0
        time.sleep(2)

    print(
        json.dumps({"status": "timeout", "index": index, "adb_target": target}),
        file=sys.stderr,
    )
    return 1


def cmd_stop(shell_dir: Path, index: int, timeout: int = 30) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    res = _run([str(manager), "api", "-v", str(index), "shutdown_player"])
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        state = _run([str(manager), "api", "-v", str(index), "player_state"])
        not_running = "player not running" in state.stdout.lower() or state.returncode != 0
        adb_down = True
        if target:
            probe = _run([str(adb), "-s", target, "get-state"])
            adb_down = probe.returncode != 0
        if not_running and adb_down:
            if target:
                _run([str(adb), "disconnect", target])
            print(json.dumps({"status": "stopped", "index": index}))
            return res.returncode
        time.sleep(1)
    print(json.dumps({"status": "stop_timeout", "index": index}), file=sys.stderr)
    return 1


def cmd_adb(shell_dir: Path, index: int, adb_args: list[str]) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    if not target:
        print(f"MuMu instance {index} has no active ADB port (is it running?).", file=sys.stderr)
        return 1
    _run([str(adb), "connect", target])
    proc = subprocess.run([str(adb), "-s", target, *adb_args])
    return proc.returncode


def cmd_screenshot(shell_dir: Path, index: int, out_path: Path) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    if not target:
        print(f"MuMu instance {index} has no active ADB port (is it running?).", file=sys.stderr)
        return 1
    _run([str(adb), "connect", target])
    res = subprocess.run([str(adb), "-s", target, "exec-out", "screencap", "-p"], capture_output=True)
    if res.returncode != 0 or not res.stdout:
        print(res.stderr.decode(errors="replace"), file=sys.stderr)
        return res.returncode or 1
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(res.stdout)
    print(str(out_path))
    return 0


SU_CANDIDATES = ("su", "/system/xbin/mu_bak", "/system/xbin/su", "/system/bin/su")


def _find_su_binary(adb: Path, target: str) -> tuple[str | None, subprocess.CompletedProcess[str] | None]:
    last_res: subprocess.CompletedProcess[str] | None = None
    for candidate in SU_CANDIDATES:
        if "/" in candidate:
            exists = _run([str(adb), "-s", target, "shell", "test", "-x", candidate])
            if exists.returncode != 0:
                continue
            resolved = candidate
        else:
            which = _run([str(adb), "-s", target, "shell", "which", candidate])
            resolved = which.stdout.strip()
            if which.returncode != 0 or not resolved:
                continue
        res = _run([str(adb), "-s", target, "shell", f"{shlex.quote(resolved)} -c id"])
        last_res = res
        if res.returncode == 0 and "uid=0(" in res.stdout:
            return resolved, res
    return None, last_res


def parse_packages_output(output: str, name_filter: str | None = None) -> list[str]:
    packages: list[str] = []
    needle = name_filter.lower() if name_filter else None
    for line in output.splitlines():
        line = line.strip()
        if line.startswith("package:"):
            pkg = line[len("package:") :].strip()
            if pkg and (needle is None or needle in pkg.lower()):
                packages.append(pkg)
    return sorted(set(packages))


def parse_pm_path_output(output: str) -> list[str]:
    paths: list[str] = []
    for line in output.splitlines():
        line = line.strip()
        if line.startswith("package:"):
            remote_path = line[len("package:") :].strip()
            if remote_path:
                paths.append(remote_path)
    return paths


def parse_wm_size(output: str) -> dict[str, int] | None:
    override: dict[str, int] | None = None
    physical: dict[str, int] | None = None
    for line in output.splitlines():
        if ":" not in line:
            continue
        label, _, value = line.partition(":")
        m = re.search(r"(\d+)\s*x\s*(\d+)", value)
        if not m:
            continue
        dims = {"width": int(m.group(1)), "height": int(m.group(2))}
        if "override" in label.lower():
            override = dims
        elif physical is None:
            physical = dims
    return override or physical


def _parse_axis_bounds(line: str) -> dict[str, int] | None:
    min_m = re.search(r"\bmin\s+(-?\d+)", line)
    max_m = re.search(r"\bmax\s+(-?\d+)", line)
    if not max_m:
        return None
    return {
        "min": int(min_m.group(1)) if min_m else 0,
        "max": int(max_m.group(1)),
    }


def parse_getevent_touchscreen(output: str) -> dict[str, object] | None:
    current_dev: str | None = None
    current_name: str | None = None
    axis_x: dict[str, int] | None = None
    axis_y: dict[str, int] | None = None

    def build_record() -> dict[str, object] | None:
        if current_dev and axis_x and axis_y:
            return {
                "device": current_dev,
                "name": current_name,
                "min_x": axis_x["min"],
                "max_x": axis_x["max"],
                "min_y": axis_y["min"],
                "max_y": axis_y["max"],
            }
        return None

    for line in output.splitlines():
        trimmed = line.strip()
        if trimmed.startswith("add device "):
            rec = build_record()
            if rec is not None:
                return rec
            parts = trimmed.split(":", 1)
            current_dev = parts[1].strip() if len(parts) > 1 else None
            current_name = None
            axis_x = None
            axis_y = None
        elif trimmed.startswith("name:"):
            current_name = trimmed.split(":", 1)[1].strip().strip('"')
        elif "ABS_MT_POSITION_X" in trimmed:
            axis_x = _parse_axis_bounds(trimmed)
        elif "ABS_MT_POSITION_Y" in trimmed:
            axis_y = _parse_axis_bounds(trimmed)

    return build_record()


def build_su_shell_command(su_path: str, command_args: list[str]) -> str:
    cmd_str = " ".join(command_args)
    return f"{shlex.quote(su_path)} -c {shlex.quote(cmd_str)}"


def cmd_root_check(shell_dir: Path, index: int) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    if not target:
        print(f"MuMu instance {index} has no active ADB port (is it running?).", file=sys.stderr)
        return 1
    _run([str(adb), "connect", target])
    shell_id = _run([str(adb), "-s", target, "shell", "id"])
    su_path, su_id = _find_su_binary(adb, target)
    adb_is_root = shell_id.returncode == 0 and "uid=0(" in shell_id.stdout
    su_works = su_path is not None and su_id is not None and su_id.returncode == 0 and "uid=0(" in su_id.stdout
    info = {
        "index": index,
        "adb_target": target,
        "root_available": adb_is_root or su_works,
        "adb_is_root": adb_is_root,
        "su_path": su_path,
        "su_id": (su_id.stdout.strip() or su_id.stderr.strip()) if su_id is not None else None,
    }
    print(json.dumps(info, indent=2))
    return 0 if info["root_available"] else 1


def cmd_su(shell_dir: Path, index: int, command_args: list[str]) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    if not target:
        print(f"MuMu instance {index} has no active ADB port (is it running?).", file=sys.stderr)
        return 1
    _run([str(adb), "connect", target])
    shell_id = _run([str(adb), "-s", target, "shell", "id"])
    if shell_id.returncode == 0 and "uid=0(" in shell_id.stdout:
        remote_cmd = f"sh -c {shlex.quote(' '.join(command_args))}"
        proc = subprocess.run([str(adb), "-s", target, "shell", remote_cmd])
        return proc.returncode
    su_path, _ = _find_su_binary(adb, target)
    if not su_path:
        print("No working su binary found on this MuMu instance.", file=sys.stderr)
        return 1
    remote_cmd = build_su_shell_command(su_path, command_args)
    proc = subprocess.run([str(adb), "-s", target, "shell", remote_cmd])
    return proc.returncode


def cmd_packages(shell_dir: Path, index: int, name_filter: str | None, include_system: bool) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    if not target:
        print(f"MuMu instance {index} has no active ADB port (is it running?).", file=sys.stderr)
        return 1
    _run([str(adb), "connect", target])
    pm_cmd = "pm list packages" if include_system else "pm list packages -3"
    res = _run([str(adb), "-s", target, "shell", pm_cmd])
    if res.returncode != 0:
        print(res.stderr or res.stdout, file=sys.stderr)
        return res.returncode
    pkgs = parse_packages_output(res.stdout, name_filter=name_filter)
    print(json.dumps({"index": index, "adb_target": target, "count": len(pkgs), "packages": pkgs}, indent=2))
    return 0


def cmd_evdev_info(shell_dir: Path, index: int) -> int:
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    if not target:
        print(f"MuMu instance {index} has no active ADB port (is it running?).", file=sys.stderr)
        return 1
    _run([str(adb), "connect", target])
    wm_res = _run([str(adb), "-s", target, "shell", "wm size"])
    screen = parse_wm_size(wm_res.stdout) if wm_res.returncode == 0 else None

    used_root = False
    su_path: str | None = None
    ev_res = _run([str(adb), "-s", target, "shell", "getevent -lp"])
    touchscreen = parse_getevent_touchscreen(ev_res.stdout) if ev_res.returncode == 0 else None

    if touchscreen is None:
        su_path, _ = _find_su_binary(adb, target)
        if su_path:
            used_root = True
            ev_res = _run([str(adb), "-s", target, "shell", build_su_shell_command(su_path, ["getevent", "-lp"])])
            if ev_res.returncode == 0:
                touchscreen = parse_getevent_touchscreen(ev_res.stdout)

    info = {
        "index": index,
        "adb_target": target,
        "screen": screen,
        "touchscreen": touchscreen,
        "used_root": used_root,
        "su_path": su_path,
    }
    print(json.dumps(info, indent=2))
    return 0 if touchscreen is not None else 1


def cmd_pull_apk(shell_dir: Path, index: int, package: str, out_dir: Path) -> int:
    """Explicit user-authorized export of base/split APKs from the local test emulator."""
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", package):
        print(f"Invalid Android package name: {package!r}", file=sys.stderr)
        return 2
    manager = _manager_exe(shell_dir)
    adb = _adb_exe(shell_dir)
    target = get_adb_target(shell_dir, manager, index)
    if not target:
        print(f"MuMu instance {index} has no active ADB port (is it running?).", file=sys.stderr)
        return 1
    _run([str(adb), "connect", target])
    pm_res = _run([str(adb), "-s", target, "shell", f"pm path {shlex.quote(package)}"])
    if pm_res.returncode != 0:
        print(pm_res.stderr or pm_res.stdout, file=sys.stderr)
        return pm_res.returncode
    remote_paths = parse_pm_path_output(pm_res.stdout)
    if not remote_paths:
        print(f"No APK paths found for package {package!r}.", file=sys.stderr)
        return 1
    out_dir.mkdir(parents=True, exist_ok=True)
    pulled: list[dict[str, str]] = []
    for idx_apk, remote_path in enumerate(remote_paths):
        filename = Path(remote_path).name or f"split_{idx_apk}.apk"
        dest = out_dir / filename
        pull_res = _run([str(adb), "-s", target, "pull", remote_path, str(dest)])
        if pull_res.returncode != 0:
            print(pull_res.stderr or pull_res.stdout, file=sys.stderr)
            return pull_res.returncode
        pulled.append({"remote": remote_path, "local": str(dest)})
    print(json.dumps({"index": index, "adb_target": target, "package": package, "pulled": pulled}, indent=2))
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="MuMu Player 12 helper for Bot Framework")
    parser.add_argument("--shell-dir", type=Path, default=DEFAULT_MUMU_SHELL)
    parser.add_argument("--index", type=int, default=None, help="MuMu player index (default: auto by name)")
    parser.add_argument("--name", default=DEFAULT_PLAYER_NAME, help="MuMu player name to match")

    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("status", help="Show instance state, settings, and ADB port")
    p_start = sub.add_parser("start", help="Launch instance and wait for ADB boot completion")
    p_start.add_argument("--timeout", type=int, default=90)
    p_stop = sub.add_parser("stop", help="Shut down instance and wait until stopped")
    p_stop.add_argument("--timeout", type=int, default=30)
    p_shot = sub.add_parser("screenshot", help="Capture PNG screenshot via ADB")
    p_shot.add_argument("output", type=Path)
    sub.add_parser("root-check", help="Check whether root (uid=0 / su / mu_bak) is active on the running instance")
    p_su = sub.add_parser("su", help="Run a root shell command via su / mu_bak")
    p_su.add_argument("su_args", nargs=argparse.REMAINDER)
    p_pkgs = sub.add_parser("packages", help="List installed packages on the emulator (third-party by default)")
    p_pkgs.add_argument("--filter", default=None, help="Optional case-insensitive package substring filter")
    p_pkgs.add_argument("--all", dest="include_system", action="store_true", help="Include system packages")
    sub.add_parser("evdev-info", help="Inspect screen resolution (wm size) and touchscreen evdev axes (getevent -lp)")
    p_pull = sub.add_parser(
        "pull-apk",
        help="Explicitly export base/split APKs for a package from this local test emulator into data/app/game",
    )
    p_pull.add_argument("package", help="Android package name (e.g. com.example.game)")
    p_pull.add_argument("--out", type=Path, default=Path("data/app/game"), help="Output directory (default: data/app/game)")
    p_adb = sub.add_parser("adb", help="Run an ADB command against this instance")
    p_adb.add_argument("adb_args", nargs=argparse.REMAINDER)

    args = parser.parse_args()
    manager = _manager_exe(args.shell_dir)
    idx = resolve_player_index(manager, args.index, args.name)

    if args.command == "status":
        return cmd_status(args.shell_dir, idx)
    if args.command == "start":
        return cmd_start(args.shell_dir, idx, args.timeout)
    if args.command == "stop":
        return cmd_stop(args.shell_dir, idx, args.timeout)
    if args.command == "screenshot":
        return cmd_screenshot(args.shell_dir, idx, args.output)
    if args.command == "root-check":
        return cmd_root_check(args.shell_dir, idx)
    if args.command == "su":
        su_args = list(args.su_args)
        if su_args and su_args[0] == "--":
            su_args = su_args[1:]
        if not su_args:
            print("Missing shell command (example: su -- id).", file=sys.stderr)
            return 2
        return cmd_su(args.shell_dir, idx, su_args)
    if args.command == "packages":
        return cmd_packages(args.shell_dir, idx, args.filter, args.include_system)
    if args.command == "evdev-info":
        return cmd_evdev_info(args.shell_dir, idx)
    if args.command == "pull-apk":
        return cmd_pull_apk(args.shell_dir, idx, args.package, args.out)
    if args.command == "adb":
        adb_args = list(args.adb_args)
        if adb_args and adb_args[0] == "--":
            adb_args = adb_args[1:]
        if not adb_args:
            print("Missing ADB arguments (example: adb -- shell getprop sys.boot_completed).", file=sys.stderr)
            return 2
        return cmd_adb(args.shell_dir, idx, adb_args)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
