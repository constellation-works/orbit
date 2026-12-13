"""Fixed-root reset strategies for paired.py."""

from __future__ import annotations

import os
import stat
import subprocess
from collections.abc import Iterator
from pathlib import Path

import perf_common as common


def tree_entries(root: Path) -> Iterator[tuple[str, os.stat_result]]:
    """Walk without following symlinks or silently discarding traversal errors."""
    root_stat = root.lstat()
    if not stat.S_ISDIR(root_stat.st_mode):
        raise common.PerfRefusal(f"fixture root is not a directory: {str(root)!r}")
    yield "", root_stat
    directories = [""]
    while directories:
        directory = directories.pop()
        with os.scandir(root / directory) as children:
            for child in children:
                name = os.path.join(directory, child.name)
                info = child.stat(follow_symlinks=False)
                yield name, info
                if stat.S_ISDIR(info.st_mode):
                    if info.st_dev != root_stat.st_dev:
                        raise common.PerfRefusal(f"fixture contains a mounted filesystem: {name!r}")
                    directories.append(name)


def identity(info: os.stat_result) -> tuple[int, int]:
    return info.st_dev, info.st_ino


def fingerprint(info: os.stat_result) -> tuple:
    # ctime changes on content or metadata writes even when an arm resets mtime.
    return identity(info), info.st_mode, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def metadata(path: Path, info: os.stat_result) -> tuple:
    attrs = tuple((name, os.getxattr(path, name, follow_symlinks=False))
                  for name in sorted(os.listxattr(path, follow_symlinks=False)))
    return info.st_mode, info.st_uid, info.st_gid, info.st_mtime_ns, attrs


def hash_file(path: Path, info: os.stat_result, counts: dict) -> str:
    digest = common.sha256_file(path)
    counts["bytes_hashed"] += info.st_size
    return digest


def sync_tree(src: Path, dest: Path, *options: str, files: bytes | None = None,
              counts: dict | None = None) -> None:
    if counts is not None:
        options = (*options, "--out-format=%i")
    result = subprocess.run(
        ["rsync", "-aX", *options, "--", f"{src}/", f"{dest}/"],
        input=files, stdout=subprocess.PIPE if counts is not None else None,
        check=False,
    )
    if counts is not None:
        for line in result.stdout.splitlines():
            counts["files_copied"] += line.startswith((b">f", b"<f"))
            counts["entries_deleted"] += line.startswith(b"*deleting")
    if result.returncode:
        raise common.PerfRefusal(
            f"rsync exited {result.returncode} while syncing {str(src)!r} to {str(dest)!r}")


class FixtureReset:
    """Keep rsync's transfer semantics and verify the opt-in checksum cache."""

    def __init__(self, root: Path, pristine: Path, mode: str):
        self.root = root
        self.pristine = pristine
        self.mode = mode
        self.setup = {"bytes_hashed": 0}
        self.digests: dict[str, str] = {}
        self.expected_metadata: dict[str, tuple] = {}

    def initialize(self) -> None:
        cached = self.mode == "cached-checksum"
        if cached and not all(hasattr(os, name) for name in ("listxattr", "getxattr")):
            raise common.PerfRefusal("cached checksums require Python xattr support")
        options = ("--modify-window=-1",) if cached else ()
        sync_tree(self.root, self.pristine, *options)
        self.sizes = {}
        self.baseline = {}
        for name, info in tree_entries(self.pristine):
            if stat.S_ISREG(info.st_mode):
                self.sizes[name] = info.st_size
            if cached:
                self.baseline[name] = info
        self.baseline_bytes = sum(self.sizes.values())
        if cached:
            for name, info in self.baseline.items():
                if not (stat.S_ISDIR(info.st_mode)
                        or (name in self.sizes and info.st_nlink == 1)):
                    raise common.PerfRefusal(f"unsupported pristine fixture entry: {name!r}")
                path = self.pristine / name
                self.expected_metadata[name] = metadata(path, info)
                if name in self.sizes:
                    self.digests[name] = hash_file(path, info, self.setup)
            self.verify(None, self.setup)

    def reset(self, counts: dict) -> None:
        if self.mode == "checksum":
            # Match rsync's pre-transfer checksum work: all sender files and
            # receiver regular files of matching size. Excludes transfer checksums.
            counts["bytes_hashed"] = self.baseline_bytes + sum(
                info.st_size for name, info in tree_entries(self.root)
                if stat.S_ISREG(info.st_mode) and info.st_size == self.sizes.get(name))
            sync_tree(self.pristine, self.root, "--checksum", "--delete", counts=counts)
            return

        pristine_count = 0
        for name, info in tree_entries(self.pristine):
            initial = self.baseline.get(name)
            if initial is None or fingerprint(info) != fingerprint(initial):
                raise common.PerfRefusal("pristine fixture changed after checksum caching")
            pristine_count += 1
        if pristine_count != len(self.baseline):
            raise common.PerfRefusal("pristine fixture changed after checksum caching")

        matching = {}
        changed = []
        for name, info in tree_entries(self.root):
            if not stat.S_ISREG(info.st_mode):
                continue
            # A hard link could point outside the disposable tree. rsync can
            # change metadata in place without transferring the file's bytes.
            if info.st_nlink != 1:
                raise common.PerfRefusal(
                    f"cached checksums cannot reset a hard-linked file: {name!r}")
            if info.st_size != self.sizes.get(name):
                continue
            digest = hash_file(self.root / name, info, counts)
            if digest == self.digests[name]:
                matching[name] = info
            else:
                changed.append(name)
        options = ("--modify-window=-1",)
        if changed:
            # Force same-size content changes. NUL-delimited paths work for
            # spaces and newlines. The second pass handles the entire tree.
            files = b"".join(os.fsencode(name) + b"\0" for name in changed)
            sync_tree(self.pristine, self.root, *options, "--ignore-times",
                      "--from0", "--files-from=-", files=files, counts=counts)
        sync_tree(self.pristine, self.root, *options, "--size-only", "--delete", counts=counts)
        self.verify(matching, counts)

    def verify(self, matching: dict[str, os.stat_result] | None, counts: dict) -> None:
        unseen = set(self.baseline)
        for name, info in tree_entries(self.root):
            if name not in unseen:
                raise common.PerfRefusal(f"fixture reset left an unexpected path: {name!r}")
            unseen.remove(name)
            path = self.root / name
            if metadata(path, info) != self.expected_metadata[name]:
                raise common.PerfRefusal(f"fixture reset metadata mismatch: {name or '.'!r}")
            if name not in self.digests:
                continue
            if matching is None:
                if identity(info) == identity(self.baseline[name]):
                    raise common.PerfRefusal(
                        f"pristine file shares the restored root inode: {name!r}")
            elif name in matching:
                if identity(info) != identity(matching[name]):
                    raise common.PerfRefusal(f"fixture reset replaced an unchanged inode: {name!r}")
                if fingerprint(info) == fingerprint(matching[name]):
                    continue
            if hash_file(path, info, counts) != self.digests[name]:
                raise common.PerfRefusal(f"fixture reset content mismatch: {name!r}")
        if unseen:
            raise common.PerfRefusal(f"fixture reset left a missing path: {min(unseen)!r}")
