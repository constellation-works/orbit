# Why — STD-16 Release engineering

Why each rule in [STD-16](STD-16.md) exists, tied to the incident behind it where there was one. Read the entry for a rule when its intent is unclear or before deviating. The rules themselves are in `STD-16.md`; this file explains them and adds none.

- **R1 (Reviewed source).** A green branch tip can hide a failed release candidate (ORB-35874).
- **R2 (Tag identity).** The development branch can advance during a build (ORB-35874).
- **R3 (Publication trigger).** A rehearsal or a promotion can otherwise publish a second time (ORB-35874).
- **R4 (Required artifacts).** One successful platform can conceal a broken install on another (ORB-35874).
- **R5 (Integrity).** Checking the source alone misses packaging errors (ORB-35874).
- **R6 (Visibility).** Two installers returned HTTP 404 while the matching binaries remained in drafts (ORB-35874).
- **R7 (Safe retries).** A second run must preserve what users already downloaded (ORB-35874).
- **R8 (Promotion source).** Promoting a later tip can include unshipped work (ORB-35874).
- **R9 (Tree equality).** Even a clean merge can produce untested content (ORB-35874).
- **R10 (Merge history).** A squash or rebase loses the direct link to the validated commit (ORB-35874).
- **R11.** Passing artifact checks cannot establish whether changes since the previous review were assessed (ORB-37208).
- **R12.** A valid signature can authenticate an older release or a different build. A checksum alone cannot establish which release the caller requested (ORB-37478).
