import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from release_matrix import ROOT, CATALOG, PACKAGES, inventory, verify_tree, windows_offline_provider


class ReleaseMatrixTest(unittest.TestCase):
    def test_windows_providers_are_distinguishable(self):
        providers = json.loads((ROOT / "docs/fixtures/windows-offline-providers.json").read_text())
        self.assertEqual([windows_offline_provider(p["ready"]) for p in providers],
                         ["transcribe.cpp", "CaptionFlow Nano"])
        self.assertEqual(providers[0]["ready"]["runtime_version"], CATALOG["cohere_version"])
        with self.assertRaises(ValueError):
            windows_offline_provider({"type":"ready", "engine":"cohere_nano", "backend":"cpu"})

    def test_inventory_covers_each_pinned_offline_platform(self):
        outputs = inventory(dict.fromkeys(PACKAGES, "a" * 64), "b" * 40)["artifacts"]
        platforms = {v["runtime"] for v in outputs.values() if v["edition"] == "offline"}
        self.assertEqual(platforms, set(CATALOG["cohere_runtimes"]))
        self.assertEqual(len(outputs), 10)
        for artifact in outputs.values():
            self.assertEqual(artifact["source"], "b" * 40)
            self.assertEqual(bool(artifact["models"]), artifact["edition"] == "offline")

    def test_missing_helpers_licenses_wrong_arch_and_markers(self):
        name = "CaptionFlow-Linux-x86_64-Offline.AppImage"
        spec = PACKAGES[name]
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            data = root / "portable/data"
            licenses = data / "licenses"
            licenses.mkdir(parents=True)
            marker = data / "offline-only.json"
            marker.write_text(json.dumps(dict(offline_only=True, cohere_only=True)))
            elf = b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\0"
            for helper in spec.helpers:
                (root / helper).write_bytes(elf)
            library = CATALOG["cohere_runtimes"][spec.runtime][0]
            sdk = data / "runtimes" / f"transcribe-{CATALOG['cohere_version']}-{spec.runtime}"
            sdk.mkdir(parents=True)
            (sdk / library).write_bytes(elf)
            for license_name in ("Apache-2.0.txt", "MODEL-NOTICES.txt", "SpeexDSP-LICENSE.txt"):
                (licenses / license_name).write_text("test")
            with patch("release_matrix.digest", return_value=CATALOG["models"]["cohere-nano"]["sha256"]):
                verify_tree(root, name)
                with self.assertRaises(ValueError):
                    verify_tree(root, "CaptionFlow-Linux-x86_64.AppImage")
                (licenses / "MODEL-NOTICES.txt").unlink()
                with self.assertRaises(FileNotFoundError):
                    verify_tree(root, name)
                (root / spec.helpers[0]).write_bytes(b"wrong")
                with self.assertRaises(ValueError):
                    verify_tree(root, name)
                (root / spec.helpers[0]).unlink()
                with self.assertRaises(FileNotFoundError):
                    verify_tree(root, name)
