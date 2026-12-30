#!/usr/bin/env python3
"""Refuse cw-sandbox's `test-support` feature in a build that ships.

With that feature the plugin broker can accept a peer by its parent process
alone, which is weaker than the PID namespace a sandbox gives it. Only tests may
turn it on, so it must come from a dev-dependency.

The check follows features as Cargo resolves them for a build without
dev-dependencies: from every workspace member with its default features, along
normal, build and target dependencies and `[features]` entries. An optional
dependency counts as enabled. It reads manifests and Cargo.lock only, so it
needs no registry.
"""

import pathlib
import sys
import tomllib


CRATE = "cw-sandbox"
FEATURE = "test-support"
SECTIONS = ("dependencies", "build-dependencies")


def member_manifests(root):
    paths = sorted((root / "crates").glob("*/Cargo.toml"))
    manifests = [tomllib.loads(path.read_text()) for path in paths]
    return {manifest["package"]["name"]: manifest for manifest in manifests}


def shipped_dependencies(manifest, shared):
    """Yield (name in this manifest, package, features) for each non-dev edge."""
    groups = [manifest, *manifest.get("target", {}).values()]
    for group in groups:
        for section in SECTIONS:
            for name, declared in group.get(section, {}).items():
                declared = declared if isinstance(declared, dict) else {}
                inherited = shared.get(name, {}) if declared.get("workspace") else {}
                inherited = inherited if isinstance(inherited, dict) else {}
                features = {*declared.get("features", ()), *inherited.get("features", ())}
                if inherited.get("default-features", declared.get("default-features", True)):
                    features.add("default")
                yield name, declared.get("package", inherited.get("package", name)), features


def enabled_by(root):
    """The chain of (package, feature) that turns the feature on, or None."""
    members = member_manifests(root)
    shared = tomllib.loads((root / "Cargo.toml").read_text())
    shared = shared.get("workspace", {}).get("dependencies", {})
    edges = {name: list(shipped_dependencies(manifest, shared))
             for name, manifest in members.items()}
    came_from = {(name, "default"): None for name in members}
    pending = list(came_from)

    def enable(item, source):
        if item not in came_from:
            came_from[item] = source
            pending.append(item)

    for name, dependencies in edges.items():
        for _, package, features in dependencies:
            for feature in sorted(features):
                enable((package, feature), (name, "its dependencies"))
    while pending:
        package, feature = item = pending.pop()
        renamed = {name: target for name, target, _ in edges.get(package, ())}
        manifest = members.get(package, {})
        for entry in manifest.get("features", {}).get(feature, ()):
            if entry.startswith("dep:"):
                continue
            dependency, slash, wanted = entry.partition("/")
            if not slash:
                enable((package, entry), item)
            else:
                dependency = dependency.removesuffix("?")
                enable((renamed.get(dependency, dependency), wanted), item)

    if (CRATE, FEATURE) not in came_from:
        return None
    chain, item = [], (CRATE, FEATURE)
    while item is not None:
        chain.append(item)
        item = came_from.get(item)
    return chain[::-1]


def check(root):
    problems = []
    chain = enabled_by(root)
    if chain:
        steps = " -> ".join(f"{package} [{feature}]" for package, feature in chain)
        problems.append(
            f"{CRATE}'s `{FEATURE}` feature is on without dev-dependencies: {steps}. "
            "Turn it on only from [dev-dependencies]"
        )
    members = member_manifests(root)
    direct = {name for name, manifest in members.items()
              if any(package == CRATE for _, package, _ in shipped_dependencies(manifest, {}))}
    if not direct:
        problems.append(f"no crate depends on {CRATE}; remove this check")
    lock = tomllib.loads((root / "Cargo.lock").read_text())
    for package in lock.get("package", ()):
        names = {dependency.split(" ")[0] for dependency in package.get("dependencies", ())}
        if CRATE in names and package["name"] not in members:
            problems.append(
                f"{package['name']} is not a workspace crate and depends on {CRATE}; "
                "this check cannot see which features it turns on"
            )
    return problems


def main(argv):
    root = pathlib.Path(argv[1]) if len(argv) > 1 else pathlib.Path(__file__).resolve().parents[2]
    problems = check(root)
    for problem in problems:
        print(problem)
    if problems:
        return 1
    print("sandbox test-support guard passed")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
