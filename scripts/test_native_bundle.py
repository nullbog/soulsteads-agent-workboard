import hashlib
import importlib.util
import json
import tempfile
import unittest
import zipfile
from pathlib import Path

MODULE_PATH = Path(__file__).with_name("package_native_bundle.py")
SPEC = importlib.util.spec_from_file_location("package_native_bundle", MODULE_PATH)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class NativeBundleTests(unittest.TestCase):
    def test_bundle_is_deterministic_and_carries_all_notices_and_checksums(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repo = root / "repo"
            crate = root / "crate"
            out_a = root / "first"
            out_b = root / "second"
            repo.mkdir()
            (repo / "LICENSE").write_text("project license\n")
            (repo / "NOTICE").write_text("project notice\n")
            (crate / "licenses").mkdir(parents=True)
            (crate / "licenses" / "LICENSE.txt").write_text("dependency license\n")
            binary = root / "binary"
            binary.write_bytes(b"native executable bytes")
            metadata = {
                "resolve": {
                    "root": "root-id",
                    "nodes": [
                        {"id": "root-id", "deps": [{"pkg": "dep-id", "dep_kinds": [{"kind": None}]}]},
                        {"id": "dep-id", "deps": []},
                    ],
                },
                "packages": [
                    {"id": "root-id", "name": "workboard", "version": "1.0", "manifest_path": str(repo / "Cargo.toml"), "license": "Apache-2.0", "license_file": None},
                    {"id": "dep-id", "name": "example-dep", "version": "2.0", "manifest_path": str(crate / "Cargo.toml"), "license": "MIT", "license_file": "licenses/LICENSE.txt"},
                ],
            }
            metadata_path = root / "metadata.json"
            metadata_path.write_text(json.dumps(metadata))

            archive_a = MODULE.create_bundle(binary, metadata_path, repo, out_a, "workboard-macos-arm64")
            archive_b = MODULE.create_bundle(binary, metadata_path, repo, out_b, "workboard-macos-arm64")

            self.assertEqual(archive_a.read_bytes(), archive_b.read_bytes())
            self.assertEqual(hashlib.sha256(archive_a.read_bytes()).hexdigest(), (out_a / "SHA256SUMS").read_text().split()[0])
            self.assertEqual((out_a / "workboard-macos-arm64" / "dependency-notices" / "example-dep-2.0" / "licenses" / "LICENSE.txt").read_text(), "dependency license\n")
            with zipfile.ZipFile(archive_a) as archive:
                self.assertIn("workboard-macos-arm64/NOTICE", archive.namelist())
                self.assertIn("workboard-macos-arm64/dependency-notices/INDEX.tsv", archive.namelist())
                self.assertEqual(archive.getinfo("workboard-macos-arm64/soulsteads-workboard").external_attr >> 16 & 0o777, 0o755)


if __name__ == "__main__":
    unittest.main()
