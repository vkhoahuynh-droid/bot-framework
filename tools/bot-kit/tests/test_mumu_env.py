import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

TOOLS_ROOT = Path(__file__).resolve().parents[2]
if str(TOOLS_ROOT) not in sys.path:
    sys.path.insert(0, str(TOOLS_ROOT))

import mumu_env


def _cp(stdout: str = "", stderr: str = "", returncode: int = 0) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args=[], returncode=returncode, stdout=stdout, stderr=stderr)


class MumuEnvTests(unittest.TestCase):
    def test_build_su_shell_command_quotes_flags(self):
        cmd = mumu_env.build_su_shell_command("/system/xbin/mu_bak", ["ls", "-la", "/data/local/tmp"])
        self.assertEqual(cmd, "/system/xbin/mu_bak -c 'ls -la /data/local/tmp'")

    def test_cmd_su_quotes_remote_command_for_mu_bak(self):
        with tempfile.TemporaryDirectory() as tmp:
            shell_dir = Path(tmp)
            (shell_dir / "MuMuManager.exe").write_text("", encoding="utf-8")
            (shell_dir / "adb.exe").write_text("", encoding="utf-8")

            recorded_proc_cmds = []

            def fake_run(cmd, check=False):
                joined = " ".join(cmd)
                if "adb -v" in joined:
                    return _cp("16416\n")
                if cmd[-2:] == ["shell", "id"]:
                    return _cp("uid=2000(shell)\n")
                if "test -x /system/xbin/mu_bak" in joined:
                    return _cp("", returncode=0)
                if "/system/xbin/mu_bak -c id" in joined:
                    return _cp("uid=0(root)\n")
                return _cp("", returncode=1)

            def fake_subproc(cmd, **kwargs):
                recorded_proc_cmds.append(cmd)
                return _cp(returncode=0)

            with patch.object(mumu_env, "_run", side_effect=fake_run), patch.object(
                mumu_env.subprocess, "run", side_effect=fake_subproc
            ):
                rc = mumu_env.cmd_su(shell_dir, 3, ["ls", "-la"])

            self.assertEqual(rc, 0)
            self.assertEqual(len(recorded_proc_cmds), 1)
            self.assertEqual(recorded_proc_cmds[0][-2], "shell")
            self.assertEqual(recorded_proc_cmds[0][-1], "/system/xbin/mu_bak -c 'ls -la'")

    def test_parsers(self):
        pkgs = mumu_env.parse_packages_output(
            "package:com.example.zeta\npackage:com.example.alpha\npackage:com.other.app\n",
            name_filter="example",
        )
        self.assertEqual(pkgs, ["com.example.alpha", "com.example.zeta"])

        paths = mumu_env.parse_pm_path_output(
            "package:/data/app/base.apk\npackage:/data/app/split_config.arm64_v8a.apk\n"
        )
        self.assertEqual(paths, ["/data/app/base.apk", "/data/app/split_config.arm64_v8a.apk"])

        self.assertEqual(
            mumu_env.parse_wm_size("Physical size: 1080x1920\nOverride size: 540x960\n"),
            {"width": 540, "height": 960},
        )

        getevent_sample = (
            "add device 1: /dev/input/event5\n"
            '  name:     "nemuVM Virtual Joystick"\n'
            "add device 2: /dev/input/event4\n"
            '  name:     "nemuVM Virtual Input"\n'
            "  events:\n"
            "    ABS (0003): ABS_MT_POSITION_X : value 0, min 0, max 540, fuzz 0, flat 0\n"
            "                ABS_MT_POSITION_Y : value 0, min 0, max 960, fuzz 0, flat 0\n"
        )
        self.assertEqual(
            mumu_env.parse_getevent_touchscreen(getevent_sample),
            {
                "device": "/dev/input/event4",
                "name": "nemuVM Virtual Input",
                "min_x": 0,
                "max_x": 540,
                "min_y": 0,
                "max_y": 960,
            },
        )

    def test_cmd_pull_apk_and_invalid_package(self):
        with tempfile.TemporaryDirectory() as tmp:
            shell_dir = Path(tmp) / "shell"
            shell_dir.mkdir()
            (shell_dir / "MuMuManager.exe").write_text("", encoding="utf-8")
            (shell_dir / "adb.exe").write_text("", encoding="utf-8")
            out_dir = Path(tmp) / "apks"

            self.assertEqual(mumu_env.cmd_pull_apk(shell_dir, 3, "bad;rm -rf /", out_dir), 2)

            pulled_calls = []

            def fake_run(cmd, check=False):
                joined = " ".join(cmd)
                if "adb -v" in joined:
                    return _cp("16416\n")
                if "pm path" in joined:
                    return _cp("package:/data/app/base.apk\npackage:/data/app/split.apk\n")
                if "pull" in cmd:
                    pulled_calls.append(cmd)
                    Path(cmd[-1]).write_bytes(b"PK")
                    return _cp("pulled\n")
                return _cp("")

            buf = io.StringIO()
            with patch.object(mumu_env, "_run", side_effect=fake_run), patch.object(sys, "stdout", buf):
                rc = mumu_env.cmd_pull_apk(shell_dir, 3, "com.example.game", out_dir)

            self.assertEqual(rc, 0)
            self.assertEqual(len(pulled_calls), 2)
            payload = json.loads(buf.getvalue())
            self.assertEqual(len(payload["pulled"]), 2)
            self.assertTrue((out_dir / "base.apk").is_file())
            self.assertTrue((out_dir / "split.apk").is_file())


if __name__ == "__main__":
    unittest.main()
