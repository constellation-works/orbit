#!/usr/bin/env python3
"""Bind cached Cargo workspace outputs to the bytes and modes of their inputs.

Cargo uses input mtimes as well as its compiler/feature/environment fingerprints.
A fresh checkout otherwise makes every workspace unit in a restored target dirty.
Only byte-identical regular files regain their original mtimes. Changed and new
inputs get a fresh mtime even when their checkout preserved an older timestamp;
Cargo still decides which units need rebuilding.
"""

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import tempfile
import time
import os


MANIFEST = ".orbit-source-inputs.json"
MAX_SOURCE_TIMESTAMP_NS = (1 << 63) - 1
# The changed-input refresh preserves the stale-build guard from F2026-09-081.
DEP_ARTIFACT_RE = re.compile(r"^(?:lib)?(.+)-[0-9a-f]{16}(?:\..+)?$")
FINGERPRINT_DIR_RE = re.compile(r"^(.+)-[0-9a-f]{16}$")


def workspace_input_files(workspace):
    """Include tracked and non-ignored untracked inputs, without following links out."""
    listing = subprocess.check_output(
        ["git", "-C", str(workspace), "ls-files", "--cached", "--others",
         "--exclude-standard", "-z"],
    )
    for name in sorted(set(os.fsdecode(listing).split("\0")) - {""}):
        path = workspace / name
        if (path.is_file() and not path.is_symlink()
                and path.resolve().is_relative_to(workspace)):
            yield name, path


def input_identity(path):
    info = path.stat()
    return {"sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "mtime_ns": info.st_mtime_ns, "mode": stat.S_IMODE(info.st_mode),
            "size": info.st_size}


def validate_source_manifest(manifest, workspace):
    """Validate the entire record before changing any input's timestamp."""
    if not isinstance(manifest, dict):
        raise ValueError("incompatible workspace source manifest")
    if (manifest.get("schema_version") != 1 or manifest.get("workspace") != str(workspace)
            or not re.fullmatch(r"[0-9a-f]{40}", manifest.get("head", ""))
            or type(manifest.get("captured_at_ns")) is not int
            or not 0 <= manifest["captured_at_ns"] < MAX_SOURCE_TIMESTAMP_NS
            or not isinstance(manifest.get("files"), dict)):
        raise ValueError("incompatible workspace source manifest")
    for name, record in manifest["files"].items():
        path = PurePosixPath(name)
        if (not name or path.is_absolute() or ".." in path.parts
                or path.as_posix() != name or not isinstance(record, dict)
                or not re.fullmatch(r"[0-9a-f]{64}", record.get("sha256", ""))
                or any(type(record.get(key)) is not int for key in ("mtime_ns", "mode", "size"))
                or not 0 <= record["mtime_ns"] <= manifest["captured_at_ns"]
                or not 0 <= record["mode"] <= 0o7777 or record["size"] < 0):
            raise ValueError(f"invalid workspace source record: {name!r}")


def capture_workspace_inputs(workspace, manifest_path):
    manifest = {
        "schema_version": 1, "workspace": str(workspace),
        "head": subprocess.check_output(
            ["git", "-C", str(workspace), "rev-parse", "HEAD"], text=True).strip(),
        "files": {name: input_identity(path)
                  for name, path in workspace_input_files(workspace)},
        "captured_at_ns": time.time_ns(),
    }
    validate_source_manifest(manifest, workspace)
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    temporary = manifest_path.with_suffix(".pending")
    temporary.write_text(json.dumps(manifest, sort_keys=True) + "\n")
    temporary.replace(manifest_path)
    return {"captured": len(manifest["files"]), "head": manifest["head"]}


def restore_workspace_inputs(workspace, manifest_path):
    if not manifest_path.exists():
        return {"cache": "miss", "reused_inputs": 0}
    manifest = json.loads(manifest_path.read_text())
    validate_source_manifest(manifest, workspace)
    changed_ns = max(time.time_ns(), manifest["captured_at_ns"] + 1)
    reused = changed = 0
    for name, path in workspace_input_files(workspace):
        current = input_identity(path)
        previous = manifest["files"].get(name)
        same = previous is not None and all(
            current[key] == previous[key] for key in ("sha256", "mode", "size"))
        modified_ns = previous["mtime_ns"] if same else changed_ns
        os.utime(path, ns=(path.stat().st_atime_ns, modified_ns))
        reused += same
        changed += not same
    return {"cache": "restored", "reused_inputs": reused, "changed_inputs": changed,
            "source_head": manifest["head"]}


def workspace_target_sets(workspace, exclude_packages):
    """Return `(kept_packages, kept_target_stems, excluded_target_stems)` from Cargo metadata."""
    raw = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
        cwd=workspace,
        text=True,
    )
    metadata = json.loads(raw)
    members = set(metadata["workspace_members"])
    packages = {pkg["name"]: pkg for pkg in metadata["packages"] if pkg["id"] in members}
    excluded = set(exclude_packages)
    unknown = sorted(excluded - set(packages))
    if unknown:
        raise ValueError(f"unknown excluded workspace packages: {', '.join(unknown)}")
    kept_packages = set(packages) - excluded
    kept_stems = set()
    excluded_stems = set()
    for name, pkg in packages.items():
        stems = excluded_stems if name in excluded else kept_stems
        for target in pkg["targets"]:
            target_name = target["name"]
            stems.add(target_name)
            stems.add(target_name.replace("-", "_"))
    # Never exclude a stem that a non-excluded workspace crate also builds.
    return kept_packages, kept_stems, excluded_stems - kept_stems


def select_workspace_target_files(target_dir, kept_packages, kept_stems, excluded_stems):
    """Select workspace-owned files under `target_dir`, omitting third-party deps
    (restored by Swatinem/rust-cache), always-dirty excluded packages, and scratch logs."""
    included = []
    excluded_count = 0
    raw_bytes = 0
    for root, dirs, files in os.walk(target_dir):
        dirs.sort()
        files.sort()
        rel_root = Path(root).relative_to(target_dir)
        parts = rel_root.parts
        # Prune scratch and third-party subtrees early while keeping counts exact.
        if not parts:
            kept_dirs = []
            for d in dirs:
                if d == "debug":
                    kept_dirs.append(d)
                else:
                    excluded_count += sum(len(subfiles) for _, _, subfiles in os.walk(Path(root) / d))
            dirs[:] = kept_dirs
        elif parts == ("debug",):
            kept_dirs = []
            for d in dirs:
                if d in ("deps", ".fingerprint", "build", "examples"):
                    kept_dirs.append(d)
                else:
                    excluded_count += sum(len(subfiles) for _, _, subfiles in os.walk(Path(root) / d))
            dirs[:] = kept_dirs
        elif len(parts) == 2 and parts[0] == "debug" and parts[1] in (".fingerprint", "build"):
            kept_dirs = []
            for d in dirs:
                match = FINGERPRINT_DIR_RE.match(d)
                pkg = match.group(1) if match else d
                if pkg in kept_packages:
                    kept_dirs.append(d)
                else:
                    excluded_count += sum(len(subfiles) for _, _, subfiles in os.walk(Path(root) / d))
            dirs[:] = kept_dirs

        for fname in files:
            fp = Path(root) / fname
            if fp.is_symlink():
                excluded_count += 1
                continue
            rel = rel_root / fname
            rel_posix = rel.as_posix()
            if "\n" in rel_posix or "\0" in rel_posix:
                raise ValueError(f"unsupported target path: {rel_posix!r}")
            keep = False
            if not parts:
                keep = fname == MANIFEST
            elif parts == ("debug",):
                stem = fname.split(".", 1)[0]
                keep = (stem in kept_stems) and (stem not in excluded_stems)
            elif parts == ("debug", "deps"):
                match = DEP_ARTIFACT_RE.match(fname)
                if match:
                    stem = match.group(1)
                    keep = (stem in kept_stems) and (stem not in excluded_stems)
            elif len(parts) >= 3 and parts[0] == "debug" and parts[1] in (".fingerprint", "build"):
                # Already pruned to kept_packages above.
                keep = True
            elif len(parts) >= 2 and parts[0] == "debug" and parts[1] == "examples":
                stem = fname.split(".", 1)[0]
                match = DEP_ARTIFACT_RE.match(fname)
                if match:
                    stem = match.group(1)
                keep = (stem in kept_stems) and (stem not in excluded_stems)
            if keep:
                included.append(f"target/{rel_posix}")
                raw_bytes += fp.lstat().st_size
            else:
                excluded_count += 1
    return included, excluded_count, raw_bytes


def pack_workspace_outputs(workspace, manifest_path, output_path, exclude_packages):
    """Pack workspace-owned target outputs and the captured source manifest into a zstd tarball."""
    if not manifest_path.is_file():
        raise ValueError(f"workspace source manifest is missing: {manifest_path}")
    zstd = shutil.which("zstd")
    if zstd is None:
        raise ValueError("zstd is required on PATH")
    started = time.monotonic()
    kept_packages, kept_stems, excluded_stems = workspace_target_sets(workspace, exclude_packages)
    included, excluded_count, raw_bytes = select_workspace_target_files(
        workspace / "target", kept_packages, kept_stems, excluded_stems
    )
    if f"target/{MANIFEST}" not in included:
        raise ValueError("workspace source manifest was not selected for packing")
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        dir=output_path.parent, prefix="workspace-cache-list-", mode="w", encoding="utf-8", delete=False
    ) as list_file:
        list_path = Path(list_file.name)
        list_file.write("\n".join(included) + "\n")
    with tempfile.NamedTemporaryFile(
        dir=output_path.parent, prefix="workspace-cache-pack-", delete=False
    ) as temp_file:
        temp_path = Path(temp_file.name)
    tar_proc = None
    zstd_proc = None
    try:
        with temp_path.open("wb") as sink:
            tar_proc = subprocess.Popen(
                ["tar", "--format=pax", "-C", str(workspace), "-T", str(list_path), "-cf", "-"],
                stdout=subprocess.PIPE,
            )
            zstd_proc = subprocess.Popen(
                [zstd, "-q", "-c", "-3", "--long=29", "-T0"],
                stdin=tar_proc.stdout,
                stdout=sink,
            )
            tar_proc.stdout.close()
            tar_status = tar_proc.wait()
            zstd_status = zstd_proc.wait()
        if tar_status or zstd_status:
            raise ValueError(f"pack failed: tar={tar_status} zstd={zstd_status}")
        compressed_bytes = temp_path.stat().st_size
        temp_path.replace(output_path)
        return {
            "compressed_bytes": compressed_bytes,
            "excluded_files": excluded_count,
            "excluded_packages": sorted(set(exclude_packages)),
            "included_files": len(included),
            "included_raw_bytes": raw_bytes,
            "wall_seconds": round(time.monotonic() - started, 3),
        }
    finally:
        for proc in (tar_proc, zstd_proc):
            if proc is not None and proc.poll() is None:
                proc.kill()
                proc.wait()
        list_path.unlink(missing_ok=True)
        temp_path.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("capture", "restore", "pack"))
    parser.add_argument("--workspace", type=Path, required=True)
    parser.add_argument("--output", type=Path, help="output archive path for pack")
    parser.add_argument(
        "--exclude-package",
        action="append",
        default=[],
        help="workspace package omitted from pack (for packages that always rebuild per commit)",
    )
    arguments = parser.parse_args()
    workspace = arguments.workspace.resolve(strict=True)
    target = workspace / "target"
    if target.is_symlink():
        parser.error("the workspace target directory must not be a symlink")
    manifest_path = target / MANIFEST
    try:
        if arguments.action == "capture":
            result = capture_workspace_inputs(workspace, manifest_path)
        elif arguments.action == "restore":
            result = restore_workspace_inputs(workspace, manifest_path)
        else:
            if arguments.output is None:
                parser.error("--output is required for pack")
            result = pack_workspace_outputs(
                workspace, manifest_path, arguments.output, arguments.exclude_package
            )
        print(json.dumps(result, sort_keys=True))
    except (OSError, ValueError, TypeError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"ci-workspace-cache: {error}\n")


if __name__ == "__main__":
    main()
