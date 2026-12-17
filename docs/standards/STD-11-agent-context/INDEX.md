<!-- canon index generator 4: written by canon from STD-11.md, its subgroups and rules.toml; do not edit -->

# STD-11 index

## common

### Layout

- R1 · portable · A skill MUST be one directory, named as the skill, holding `SKILL.md`.
- R2 · local · A skill MUST have one canonical directory.

### Name and description

- R3 · portable · `name` MUST equal the name the skill is installed under: its directory name or, for a skill an Orbit plugin ships in `.…
- R4 · portable · `description` MUST say what the skill does and when to use it, in the third person, in at most 1,024 characters.
- R5 · review · Frontmatter MUST hold `name` and `description`.

### SKILL.md

- R6 · review · `SKILL.md` MUST hold these parts and no other:
- R7 · review · Every line of a context file (a skill or an instruction file) MUST be something the agent would get wrong, or could not…
- R8 · portable · Every file under `references/`, `scripts/` and `assets/` MUST be linked from `SKILL.md` by a relative path, with the co…

### References

- R9 · review · A reference MUST cover one task or one subject that a reader needs whole, be named for it (`references/handoffs.md`), a…
- R10 · portable · References MUST be one level deep: a file reachable only through another reference is not allowed.

### Writing

- R11 · portable · Instructions in a context file MUST be imperative and addressed to the agent: numbered steps for a sequence, bullets fo…
- R12 · review · The freedom a step leaves MUST match its risk.
- R13 · review · Where the form of the output matters, the skill MUST give a template in `assets/` or one worked example, not a descript…
- R14 · review · A context file MUST describe the repository or procedure as it is now, in the present tense.
- R15 · review · A step that writes outside the working tree, deletes, sends, publishes or spends MUST be marked as such, with the confi…
- R26 · review · No quoted people in published context. A published context file (a skill, bundled reference or brief, or instruction fi…
- R27 · review · Every sentence carries an instruction. Every sentence of a context file outside code fences MUST carry a rule, a condit…
- R30 · review · A context MUST state each fact once.

### Size

- R16 · portable · Every context file MUST have a size budget, and CI MUST check it.
- R29 · local · Context an agent rereads (a prompt, a wake brief, a digest, a tool result) MUST have a fixed upper size that does not g…

### Staying true

- R17 · portable · Every relative link and every path a context file names MUST resolve, and CI MUST check it.
- R18 · review · A change MUST edit a context file only when what the agent does changes: when it adds, changes or removes a rule, comma…
- R19 · portable · A skill MUST keep at least three evaluation cases in `evals/`: a request that should load it, a request that should not…
- R28 · review · A trim keeps every rule. A change MAY shorten or reword a context file without changing what the agent does; §R18 does…

### Instruction files

- R20 · portable · `AGENTS.md` MUST be the one source file in a directory that has instructions.
- R21 · review · A subdirectory MAY have its own instruction file only for rules that do not apply to the rest of the repository (a crat…
- R22 · review · An instruction file holds four kinds of content and no other: what the repository is (§R23); rules the code does not sh…
- R23 · review · An instruction file MUST open with a title and an introduction of at most three sentences: what the repository is, and…
- R24 · review · The sections `Rules`, `Branching`, `Gates`, `Code` and `Tests` MUST carry these names and this order where they exist.
- R25 · portable · A root instruction file MUST be at most 8,000 bytes and a subdirectory's at most 4,000 bytes, and CI MUST check it.
