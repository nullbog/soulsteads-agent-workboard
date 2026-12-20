"""Exercise the exact artifact manifest code with local files and read-only stubs."""
from hashlib import sha256
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/release-manifest.py"
exports = runpy.run_path(SCRIPT)
TAG, REPO, COMMIT = "v0.5.0", "soulsteads/soulsteads-agent-workboard", "a" * 40
PRODUCT = "soulsteads-agent-workboard"
MATRIX = {
    "linux-aarch64": [f"{PRODUCT}-linux-aarch64.tar.gz", f"{PRODUCT}_0.5.0-1_arm64.deb"],
    "linux-x86_64": [f"{PRODUCT}-linux-x86_64.tar.gz", f"{PRODUCT}_0.5.0-1_amd64.deb"],
    "macos-arm64": [f"{PRODUCT}-macos-arm64.tar.gz"],
    "macos-x86_64": [f"{PRODUCT}-macos-x86_64.tar.gz"],
}


class ReleaseAssets(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.payload = self.root / "dist"
        self.payload.mkdir()
        self.names = sorted(name for names in MATRIX.values() for name in names)
        for name in self.names:
            (self.payload / name).write_text("Synthetic asset " + name)

    def test_canonical_archive_ignores_ownership_mode_and_mtime(self):
        bundle = self.root / "forge"
        bundle.mkdir()
        binary = bundle / "soulsteads-workboard"
        binary.write_text("fixture binary")
        binary.chmod(0o711)
        a, b = self.root / "a.tar.gz", self.root / "b.tar.gz"
        exports["pack"](bundle, a, 1_725_000_000)
        binary.chmod(0o755)
        exports["pack"](bundle, b, 1_725_000_000)
        self.assertEqual(a.read_bytes(), b.read_bytes())
        with tarfile.open(b) as tar:
            member = tar.getmember("forge/soulsteads-workboard")
            self.assertEqual((member.uid, member.gid, member.mode), (0, 0, 0o755))
        with self.assertRaises(FileExistsError):
            exports["pack"](bundle, a, 1_725_000_000)

    def test_symlink_archive_is_refused_without_partial_output(self):
        bundle = self.root / "forge"
        bundle.mkdir()
        (bundle / "unexpected").symlink_to("/tmp")
        output = self.root / "no.tar.gz"
        with self.assertRaises(ValueError):
            exports["pack"](bundle, output, 1_725_000_000)
        self.assertFalse(output.exists())

    def test_manifest_is_exact_and_ordered(self):
        exports["generate_checksums"](TAG, self.payload)
        manifest = (self.payload / "SHA256SUMS").read_text()
        self.assertEqual([row.split()[1] for row in manifest.splitlines()], self.names)
        with self.assertRaises(ValueError):
            exports["generate_checksums"](TAG, self.payload)

    def test_unexpected_file_or_missing_file_is_refused(self):
        (self.payload / ".unverified").touch()
        with self.assertRaises(ValueError):
            exports["generate_checksums"](TAG, self.payload)
        (self.payload / ".unverified").unlink()
        (self.payload / self.names[0]).unlink()
        with self.assertRaises(ValueError):
            exports["generate_checksums"](TAG, self.payload)

    def release_fixtures(self):
        exports["generate_checksums"](TAG, self.payload)
        assets = [
            {"name": path.name, "state": "uploaded", "size": path.stat().st_size,
             "digest": "sha256:" + sha256(path.read_bytes()).hexdigest(),
             "browser_download_url": f"https://github.com/{REPO}/releases/download/{TAG}/{path.name}"}
            for path in self.payload.iterdir()
        ]
        return assets, (self.payload / "SHA256SUMS").read_bytes()

    def verify(self, assets, manifest, target=COMMIT):
        release = {"id": 42, "tag_name": TAG, "draft": False, "prerelease": False}
        ref = f"refs/tags/{TAG}"
        asset_url = f"https://github.com/{REPO}/releases/download/{TAG}/SHA256SUMS"
        with patch("subprocess.check_output", side_effect=[
            json.dumps(release), f"{'b' * 40}\t{ref}\n{target}\t{ref}^{{}}\n",
            json.dumps(assets), manifest,
        ]) as command:
            exports["verify_published"](TAG, REPO, "42", COMMIT)
        ops = [call.args[0] for call in command.call_args_list]
        self.assertEqual(ops[:3], [
            ["gh", "api", f"repos/{REPO}/releases/42"],
            ["git", "ls-remote", f"https://github.com/{REPO}.git", ref, ref + "^{}"],
            ["gh", "api", f"repos/{REPO}/releases/42/assets?per_page=100"],
        ])
        self.assertEqual(ops[3][0], "curl")
        self.assertEqual(ops[3][-1], asset_url)
        self.assertNotIn("--request", ops[3])
        self.assertNotIn("--data-binary", ops[3])

    def test_accepts_only_existing_exact_bytes_and_tag(self):
        assets, manifest = self.release_fixtures()
        self.verify(assets, manifest)
        with self.assertRaisesRegex(ValueError, "peel"):
            self.verify(assets, manifest, target="c"*40)
        with self.assertRaisesRegex(ValueError, "checksum manifest bytes"):
            self.verify(assets, manifest+b"\n")

    def test_no_missing_extra_or_inconsistent_payloads(self):
        assets, manifest = self.release_fixtures()
        with self.assertRaisesRegex(ValueError, "six release payloads"):
            self.verify(assets[:-1], manifest)
        payload = next(asset for asset in assets if asset["name"] != "SHA256SUMS")
        payload["digest"] = "sha256:" + "f"*64
        with self.assertRaisesRegex(ValueError, "must cover"):
            self.verify(assets, manifest)

    def matrix_fixtures(self, tag=TAG):
        staging = self.root / "matrix"
        staging.mkdir()
        for platform, payloads in MATRIX.items():
            folder = staging / f"workboard-{platform}"
            folder.mkdir()
            for original in payloads:
                name = original.replace("0.5.0-1", "0.5.0~rc.1+build-2-1") if tag != TAG else original
                (folder / name).write_bytes((self.payload / original).read_bytes())
            exports["generate_checksums"](tag, folder, platform)
        return staging

    def test_collects_four_platforms_and_one_manifest(self):
        staging = self.matrix_fixtures()
        output = self.root / "assets"
        exports["collect"](TAG, staging, output)
        self.assertEqual(sorted(path.name for path in output.iterdir()), sorted([*self.names, "SHA256SUMS"]))
        rows = (output / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(rows, [f"{sha256((self.payload / name).read_bytes()).hexdigest()}  {name}"
                                for name in self.names])

    def test_collects_semver_prerelease_debs(self):
        tag = "v0.5.0-rc.1+build-2"
        staging = self.matrix_fixtures(tag)
        output = self.root / "assets"
        exports["collect"](tag, staging, output)
        for arch in ("amd64", "arm64"):
            self.assertTrue((output / f"{PRODUCT}_0.5.0~rc.1+build-2-1_{arch}.deb").is_file())
        self.assertEqual(exports["payloads"]("v0.5.0+build-2", "linux-aarch64")[1],
                         f"{PRODUCT}_0.5.0+build-2-1_arm64.deb")

    def test_rejects_inconsistent_matrix_payloads(self):
        for defect in ("missing-platform", "extra-platform", "missing-deb", "extra-deb",
                       "hidden", "changed", "missing-entry", "duplicate", "alternate-path",
                       "symlink", "wrong-version"):
            with self.subTest(defect=defect):
                staging = self.matrix_fixtures()
                part = staging / "workboard-linux-aarch64"
                archive, deb = (part / name for name in MATRIX["linux-aarch64"])
                manifest = part / "SHA256SUMS"
                tag = TAG
                if defect == "missing-platform":
                    (staging / "workboard-macos-arm64").rename(staging / "workboard-macos-arm64-held")
                elif defect == "extra-platform":
                    (staging / "workboard-linux-riscv64").mkdir()
                elif defect == "missing-deb":
                    deb.unlink()
                elif defect == "extra-deb":
                    (part / deb.name.replace("0.5.0", "0.4.1")).touch()
                elif defect == "hidden":
                    (part / ".unlisted").touch()
                elif defect == "changed":
                    archive.write_bytes(b"changed after checksums")
                elif defect == "missing-entry":
                    manifest.write_text("")
                elif defect == "duplicate":
                    manifest.write_text(manifest.read_text() * 2)
                elif defect == "alternate-path":
                    manifest.write_text(manifest.read_text().replace(archive.name, "./" + archive.name))
                elif defect == "symlink":
                    archive.unlink()
                    archive.symlink_to(self.payload / archive.name)
                elif defect == "wrong-version":
                    tag = "v0.4.1"
                output = self.root / "assets"
                with self.assertRaises(ValueError):
                    exports["collect"](tag, staging, output)
                self.assertFalse(output.exists())
                staging.rename(self.root / defect)

    @unittest.skipUnless((ROOT / ".github/workflows/release.yml").is_file(), "requires the source checkout workflow")
    def test_actions_build_native_packages_and_verify_release_read_only(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        for runner in ("ubuntu-24.04", "ubuntu-24.04-arm", "macos-15-intel", "macos-15"):
            self.assertIn(f"runner: {runner},", workflow)
        self.assertIn("scripts/build-linux-bundle.sh", workflow)
        self.assertIn("scripts/build-macos-bundle.sh", workflow)
        self.assertIn("scripts/package-deb.py", workflow)
        self.assertIn("scripts/validate_release_first_run.py", workflow)
        self.assertIn("sudo apt-get install -y --no-install-recommends", workflow)
        self.assertIn("contents: read", workflow)
        self.assertNotIn("contents: write", workflow)
        self.assertNotIn("release upload", workflow)
        self.assertIn("verify-published", workflow)
        trigger = workflow.split("\non:\n", 1)[1].split("\npermissions:\n", 1)[0]
        self.assertRegex(trigger, r"(?m)^  pull_request:$(?!\n(?:[ \t]*\n)* {4}\S)")
        builder = (ROOT / "scripts/build-macos-bundle.sh").read_text()
        self.assertIn("--bin soulsteads-workboard", builder)


if __name__ == "__main__":
    unittest.main()
