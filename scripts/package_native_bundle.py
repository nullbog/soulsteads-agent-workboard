#!/usr/bin/env python3
"""Package a native Workboard executable with its notices and deterministic checksums."""
import argparse
import hashlib
import json
import re
import shutil
import stat
import sys
import zipfile
from pathlib import Path

LEGAL = re.compile(r"(license|licence|copying|copyright|notice|patents|unlicense)(?:$|[._-])", re.I)


def package_notices(metadata_path, repo_root, bundle):
    metadata = json.loads(Path(metadata_path).read_text())
    resolve = metadata["resolve"]
    nodes = {node["id"]: node for node in resolve["nodes"]}
    packages = {package["id"]: package for package in metadata["packages"]}
    root = resolve["root"]
    selected = set()
    pending = [root]
    while pending:
        package_id = pending.pop()
        if package_id in selected:
            continue
        selected.add(package_id)
        pending.extend(dep["pkg"] for dep in nodes[package_id]["deps"]
                       if any(kind["kind"] != "dev" for kind in dep["dep_kinds"]))

    notices = bundle / "dependency-notices"
    notices.mkdir()
    rows = []
    for package_id in sorted(selected - {root}):
        package = packages[package_id]
        source = Path(package["manifest_path"]).parent.resolve()
        name = f"{package['name']}-{package['version']}"
        target = notices / name
        files = {path for path in source.rglob("*")
                 if path.is_file() and LEGAL.match(path.name) and path.suffix != ".rs"}
        if package["license_file"]:
            files.add(source / package["license_file"])
        if not files:
            raise ValueError(f"No declared license or notice files for {name}")
        copied = []
        for path in sorted(files):
            relative = path.relative_to(source)
            if ".." in relative.parts or not path.resolve().is_relative_to(source):
                raise ValueError(f"License file outside crate: {name}")
            if not path.read_bytes().strip():
                raise ValueError(f"Empty license file for {name}: {relative}")
            destination = target / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, destination)
            copied.append(relative.as_posix())
        rows.append(f"{name}\t{package['license'] or 'See packaged license file'}\t{', '.join(copied)}\n")
    (notices / "INDEX.tsv").write_text(
        "Crate\tDeclared license\tBundled notice files\n" + "".join(rows)
    )


def sha256(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def create_bundle(binary, metadata_path, repo_root, output_dir, bundle_name):
    binary, repo_root, output_dir = Path(binary), Path(repo_root), Path(output_dir)
    bundle = output_dir / bundle_name
    bundle.mkdir(parents=True)
    executable = bundle / "soulsteads-workboard"
    shutil.copyfile(binary, executable)
    executable.chmod(0o755)
    for notice in ("LICENSE", "NOTICE"):
        shutil.copyfile(repo_root / notice, bundle / notice)
    package_notices(metadata_path, repo_root, bundle)

    archive = output_dir / f"{bundle_name}.zip"
    fixed_time = (1980, 1, 1, 0, 0, 0)
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as output:
        for path in sorted(p for p in bundle.rglob("*") if p.is_file()):
            relative = path.relative_to(output_dir).as_posix()
            info = zipfile.ZipInfo(relative, fixed_time)
            mode = 0o755 if path == executable else 0o644
            info.external_attr = (stat.S_IFREG | mode) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            output.writestr(info, path.read_bytes(), compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    checksum_lines = [f"{sha256(archive)}  {archive.name}\n",
                      f"{sha256(executable)}  {bundle_name}/soulsteads-workboard\n"]
    (output_dir / "SHA256SUMS").write_text("".join(checksum_lines))
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--metadata", required=True)
    parser.add_argument("--repo-root", required=True)
    parser.add_argument("--output-dir", required=True)
    parser.add_argument("--bundle-name", required=True)
    args = parser.parse_args()
    try:
        print(create_bundle(args.binary, args.metadata, args.repo_root, args.output_dir, args.bundle_name))
    except (OSError, KeyError, ValueError, json.JSONDecodeError) as error:
        print(f"package_native_bundle: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
