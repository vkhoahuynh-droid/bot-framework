from pathlib import Path
import sys
import tempfile
import unittest
import zipfile

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import apk_recon


class ApkReconTests(unittest.TestCase):
    def test_missing_and_empty_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            missing = apk_recon.recon_directory(root)
            self.assertEqual(missing["status"], "missing")
            (root / "data/app/game").mkdir(parents=True)
            empty = apk_recon.recon_directory(root)
            self.assertEqual(empty["status"], "empty")
            self.assertEqual(empty["apk_count"], 0)

    def test_unity_il2cpp_apk_recon(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            apk_dir = root / "data/app/game"
            apk_dir.mkdir(parents=True)
            apk_path = apk_dir / "base.apk"

            with zipfile.ZipFile(apk_path, "w") as zf:
                zf.writestr("lib/arm64-v8a/libil2cpp.so", b"\x7fELF")
                zf.writestr("assets/bin/Data/data.unity3d", b"UnityFS\x00\x00\x00")
                zf.writestr("assets/dict.json", b'{"words": ["CAT"]}')
                zf.writestr(
                    "assets/bin/Data/Managed/Metadata/global-metadata.dat",
                    b"\x00RateUsDialog\x00FirstRunTutorial\x00SpecialOfferPopup\x00"
                    b"MilestoneLevelMechanicController\x00DiamondLevelMechanicHelper\x00",
                )
                zf.writestr(
                    "classes.dex",
                    b"dex\n035\x00Lcom/applovin/mediation/MaxAd;\x00Lcom/game/LevelUnlockDialog;\x00",
                )

            report = apk_recon.recon_directory(root)
            self.assertEqual(report["status"], "present")
            self.assertEqual(report["apk_count"], 1)
            self.assertEqual(report["summary"]["engines"], ["unity_il2cpp"])
            self.assertEqual(report["summary"]["abis"], ["arm64-v8a"])
            self.assertIn("applovin", report["summary"]["ad_sdks"])

            apk_info = report["apks"][0]
            self.assertEqual(len(apk_info["sha256"]), 64)
            self.assertEqual(apk_info["assets"]["plaintext_count"], 1)
            self.assertEqual(apk_info["assets"]["packed_count"], 1)
            self.assertEqual(apk_info["assets"]["unityfs_count"], 1)
            self.assertIn("RateUsDialog", apk_info["ui_symbols"])
            self.assertIn("FirstRunTutorial", apk_info["ui_symbols"])
            self.assertIn("SpecialOfferPopup", apk_info["ui_symbols"])
            self.assertIn("MilestoneLevelMechanicController", apk_info["mechanic_symbols"])
            self.assertIn("DiamondLevelMechanicHelper", apk_info["mechanic_symbols"])
            self.assertNotIn("RateUsDialog", apk_info["mechanic_symbols"])

    def test_rejects_unsafe_relative_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(ValueError):
                apk_recon.recon_directory(Path(tmp).resolve(), rel_dir="../outside")


if __name__ == "__main__":
    unittest.main()
