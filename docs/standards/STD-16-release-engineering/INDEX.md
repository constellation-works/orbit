<!-- canon index generator 4: written by canon from STD-16.md, its subgroups and rules.toml; do not edit -->

# STD-16 index

## common

### Release candidate

- R1 · review · For a normal release, the release guide MUST require a preparation pull request into `agent-main` and successful requir…
- R2 · review · The release job MUST build the commit identified by the pushed version tag and verify that the packaged version matches…
- R3 · review · Only an authorized version tag push MAY create a public release.
- R11 · local · Before tagging, the release owner MUST verify security review coverage through the exact candidate commit.

### Publication

- R4 · review · The workflow MUST declare the supported targets and required assets, including installers and checksums, and block publ…
- R5 · review · Before publication, the job MUST verify each binary against the checksum that will ship with it and smoke-test installa…
- R6 · review · A successful tag workflow MUST automatically publish the verified assets and release notes together under the tag.
- R7 · review · A retry MUST refuse to replace a public release or overwrite its published assets.
- R12 · local · For signed releases, the publisher MUST bind the product, exact release tag and each artifact’s name, target and digest…

### Promotion

- R8 · review · After a normal release succeeds, the promotion procedure MUST open a pull request to `main` from the exact tagged commi…
- R9 · review · Before merging, the promotion procedure MUST reject conflicts and require the proposed merge tree to equal the tagged t…
- R10 · review · Promotion MUST use a merge commit.
