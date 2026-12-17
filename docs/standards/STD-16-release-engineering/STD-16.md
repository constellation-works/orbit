---
id: STD-16-release-engineering
title: Release engineering
summary: Verify and publish a tagged release, then promote its exact source to the production branch.
tags: [standard]
version: 3
status: active
concern: "Does the release pipeline publish verified artifacts from the reviewed tag and promote exactly that source?"
created_date: 2026-12-12
updated_date: 2026-12-15
last_validated: 2026-12-12
related: [STD-04-testing-and-verification, STD-09-project-docs]
binds:
  tags: [release, release-engineering]
  globs: [".github/workflows/release*.yml", ".github/workflows/release*.yaml", "RELEASING.md"]
---

# Release engineering

These rules cover repositories that ship versioned GitHub releases. A normal release starts on `agent-main`. A documented hotfix may start on `main`. Publication and promotion are separate operations.

This standard is a directory. This file holds the binding text: the rules, where they apply, and how to deviate. Beside it, [`why.md`](why.md) gives the reason for each rule, [`checks.md`](checks.md) the gate that enforces it, [`exemplars.md`](exemplars.md) worked examples, and [`CHANGELOG.md`](CHANGELOG.md) what changed in each version.

## Rules

### Release candidate

- **R1.** For a normal release, the release guide MUST require a preparation pull request into `agent-main` and successful required checks on its merged commit before tagging.
- **R2.** The release job MUST build the commit identified by the pushed version tag and verify that the packaged version matches the tag.
- **R3.** Only an authorized version tag push MAY create a public release. Pull requests, branch pushes including merges to `main`, and manual validation runs MUST NOT publish a new release.
- **R11.** Before tagging, the release owner MUST verify security review coverage through the exact candidate commit. Account for every change since the last verified ancestor, including manual merges and hotfixes. Without a verified baseline, review the full candidate. Missing evidence, gaps or unresolved release blockers MUST prevent clearance. A changed candidate requires a new verdict and review of any uncovered changes.

### Publication

- **R4.** The workflow MUST declare the supported targets and required assets, including installers and checksums, and block publication if a required build, check or asset is missing or failed.
- **R5.** Before publication, the job MUST verify each binary against the checksum that will ship with it and smoke-test installation for each supported target using the candidate assets.
- **R6.** A successful tag workflow MUST automatically publish the verified assets and release notes together under the tag. It MUST NOT require a separate manual draft publication step.
- **R7.** A retry MUST refuse to replace a public release or overwrite its published assets. It MAY verify identical results and finish without writing.
- **R12.** For signed releases, the publisher MUST bind the product, exact release tag and each artifact’s name, target and digest in signed metadata. Before publication, installation, update or recovery, each verifier MUST validate the signature against an independently trusted key, match the signed identity to the requested release and target, and verify the artifact digest before executing or replacing anything. Missing, ambiguous or mismatched identity MUST stop the operation.

### Promotion

- **R8.** After a normal release succeeds, the promotion procedure MUST open a pull request to `main` from the exact tagged commit and verify its ancestry on `agent-main`.
- **R9.** Before merging, the promotion procedure MUST reject conflicts and require the proposed merge tree to equal the tagged tree. It MUST stop on any difference, including an unreconciled hotfix.
- **R10.** Promotion MUST use a merge commit. The procedure MUST verify that its second parent is the tagged commit and its tree matches the tag.

## Applies to

- Repositories that publish versioned GitHub releases.

## Deviations

An adopting repo that departs from a rule records a decision in its own design docs, citing `STD-16@1 §Rn` and the reason. It never edits its vendored copy of this standard.
