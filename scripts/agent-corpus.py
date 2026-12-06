#!/usr/bin/env python3
"""Generate corpus indexes or materialize deterministic task-history appends.

No network, commits, task mutations or merges. Materialization leaves a batch
of repository changes for normal review; replaying a batch is idempotent.
"""
import argparse
from datetime import date
import hashlib
import json
import re
from pathlib import Path
import sys

import yaml

KINDS = {"decision": "decisions", "guideline": "guidelines"}
DOCUMENT_NAME = re.compile(r"(?:(?P<number>[0-9]{4})-)?(?P<slug>[a-z0-9][a-z0-9-]*)\.md")
SECTIONS = {
    "decision": ["Scope", "Entries"],
    "guideline": ["Rule", "Rationale", "Escalation"],
}


def valid_first_seen(value):
    if type(value) is date:
        return True
    if not isinstance(value, str) or not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", value):
        return False
    try:
        date.fromisoformat(value)
    except ValueError:
        return False
    return True


def corpus_documents(corpus):
    rows = []
    slugs = set()
    numbers = {kind: set() for kind in KINDS}
    unnumbered = {}
    # A date-bearing numbered name establishes numbering for that kind.
    # Without that evidence, digit-prefixed names remain legacy slugs.
    numbered_kinds = set()
    for path in corpus.rglob("*.md"):
        if path.name == "INDEX.md" or path.is_symlink():
            continue
        raw = path.read_text(encoding="utf-8")
        if raw.startswith("---\n"):
            frontmatter, delimiter, _ = raw[4:].partition("\n---\n")
            if delimiter:
                try:
                    meta = yaml.safe_load(frontmatter)
                except (ValueError, yaml.YAMLError):
                    continue
                name = DOCUMENT_NAME.fullmatch(path.name)
                if isinstance(meta, dict) and "first_seen" in meta and name and name["number"]:
                    if isinstance(meta.get("type"), str):
                        numbered_kinds.add(meta["type"])
    for path in sorted(corpus.rglob("*.md")):
        if path.name == "INDEX.md":
            continue
        if path.is_symlink():
            raise ValueError(f"corpus symlink refused: {path}")
        raw = path.read_text(encoding="utf-8")
        if not raw.startswith("---\n"):
            raise ValueError(f"{path}: frontmatter required")
        frontmatter, delimiter, body = raw[4:].partition("\n---\n")
        if not delimiter:
            raise ValueError(f"{path}: closing frontmatter delimiter required")
        try:
            meta = yaml.safe_load(frontmatter)
        except (ValueError, yaml.YAMLError) as error:
            raise ValueError(f"{path}: invalid frontmatter: {error}") from error
        if not isinstance(meta, dict):
            raise ValueError(f"{path}: frontmatter must be a mapping")
        name = DOCUMENT_NAME.fullmatch(path.name)
        if name is None:
            raise ValueError(f"{path}: filename must be a lowercase mechanism or topic slug")
        number, slug = name.groups()
        kind = meta.get("type")
        relative = path.relative_to(corpus).as_posix()
        if not isinstance(kind, str) or kind not in KINDS or path.parent != corpus / KINDS[kind]:
            raise ValueError(f"{path}: type must match its direct type directory")
        if kind not in numbered_kinds:
            number, slug = None, path.stem
        slug_key = (kind, slug)
        if slug_key in slugs:
            raise ValueError(f"{path}: duplicate corpus slug {slug}")
        slugs.add(slug_key)
        if number is None:
            unnumbered.setdefault(kind, path)
        else:
            if number == "0000":
                raise ValueError(f"{path}: corpus numbers start at 0001")
            if number in numbers[kind]:
                raise ValueError(f"{path}: duplicate corpus number {number}")
            numbers[kind].add(number)
            if not valid_first_seen(meta.get("first_seen")):
                raise ValueError(f"{path}: numbered documents require a valid first_seen (YYYY-MM-DD)")
        if not isinstance(meta.get("status"), str) or meta["status"] not in {"active", "draft", "resolved", "superseded"}:
            raise ValueError(f"{path}: invalid status")
        for key in ("applies_to", "links"):
            if not isinstance(meta.get(key), list) or any(not isinstance(v, str) or not v for v in meta[key]):
                raise ValueError(f"{path}: {key} must be a list of nonempty strings")
        if not meta["applies_to"] or any(not name.replace("_", "a").isascii() or not name.replace("_", "a").isalnum() for name in meta["applies_to"]):
            raise ValueError(f"{path}: invalid applies_to activity")
        title = next((line[2:].strip() for line in body.splitlines() if line.startswith("# ")), None)
        if not title or any(ch in title + relative for ch in "|\r\n<>"):
            raise ValueError(f"{path}: unsafe title or filename")
        headings = [line[3:].strip() for line in body.splitlines() if line.startswith("## ")]
        if any(section not in headings for section in SECTIONS[kind]):
            raise ValueError(f"{path}: expected sections {SECTIONS[kind]}")
        row = {"path": relative, "type": kind, "status": meta["status"],
               "applies_to": sorted(set(meta["applies_to"])), "title": title, "links": meta["links"]}
        if number is not None:
            row["number"] = int(number)
        rows.append(row)
    for kind, path in unnumbered.items():
        if numbers[kind]:
            raise ValueError(f"{path}: cannot mix numbered and unnumbered corpus documents")
    return rows


def generate_index(corpus, check):
    rows = corpus_documents(corpus)
    lines = ["# Workspace agent corpus", "", "Generated by `scripts/agent-corpus.py`; do not edit.",
             "", "<!-- agent-corpus-schema: 1 -->", "", "| Document | Type | Status | Activities |",
             "| --- | --- | --- | --- |"]
    for row in rows:
        lines.append(f"| [{row['title']}]({row['path']}) | {row['type']} | {row['status']} | {', '.join(row['applies_to'])} |")
    lines.append("")
    for row in rows:
        # Single-line JSON is the versioned runtime read boundary. Escape HTML
        # delimiters so frontmatter cannot terminate the enclosing comment.
        encoded = json.dumps({key: value for key, value in row.items() if key != "number"}, sort_keys=True, ensure_ascii=True).replace("<", "\\u003c").replace(">", "\\u003e")
        lines.append(f"<!-- agent-corpus-row {encoded} -->")
    expected = "\n".join(lines) + "\n"
    target = corpus / "INDEX.md"
    if target.is_symlink():
        raise ValueError(f"corpus symlink refused: {target}")
    if check:
        if not target.exists() or target.read_text(encoding="utf-8") != expected:
            raise ValueError(f"{target} is stale; run scripts/agent-corpus.py")
    else:
        target.write_text(expected, encoding="utf-8")
    print(f"{'verified' if check else 'generated'} {target}")


def outbox_records(value):
    """Accept task.show JSON (including a wrapped value), or a batch of them."""
    if isinstance(value, list):
        for item in value:
            yield from outbox_records(item)
    elif isinstance(value, dict):
        if "value" in value:
            yield from outbox_records(value["value"])
        history = value.get("history", [])
        if not isinstance(history, list):
            raise ValueError("invalid corpus history")
        for event in history:
            if not isinstance(event, dict):
                raise ValueError("invalid corpus history event")
            if event.get("event") == "agent_corpus_append" and event.get("by") == "system":
                note = event.get("note")
                if not isinstance(note, str):
                    raise ValueError("invalid corpus append note")
                record = json.loads(note)
                if not isinstance(record, dict):
                    raise ValueError("invalid corpus append record")
                yield record


def materialize(repo, corpus, sources, rows):
    destinations = {}
    for row in rows:
        path = Path(row["path"])
        slug = DOCUMENT_NAME.fullmatch(path.name)["slug"] if "number" in row else path.stem
        destinations[(corpus / path.parent, slug)] = corpus / path
    proposals = {}
    for source in sources:
        for record in outbox_records(json.loads(source.read_text(encoding="utf-8"))):
            if record.get("schema_version") != 1 or set(record) != {"schema_version", "id", "path", "section", "entry"}:
                raise ValueError("invalid corpus append schema")
            if not isinstance(record["id"], str) or not isinstance(record["entry"], dict):
                raise ValueError("invalid corpus append identity or entry")
            relative = Path(record["path"])
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError("corpus append destination escapes repository")
            target = repo / relative
            if target.is_symlink() or not target.resolve().is_relative_to(corpus.resolve()):
                raise ValueError("corpus append destination escapes corpus")
            kind = {"Entries": "decisions"}.get(record["section"])
            name = DOCUMENT_NAME.fullmatch(target.name)
            if kind is None or target.parent != corpus / kind or name is None:
                raise ValueError("corpus append has invalid section or destination")
            destination = destinations.get((target.parent, target.stem))
            if destination is None:
                destination = destinations.get((target.parent, name["slug"]))
            if destination is None:
                raise ValueError(f"{target}: create and review the topic doc before materializing appends")
            key = record["id"]
            proposal = (destination, record)
            if key in proposals and proposals[key] != proposal:
                raise ValueError(f"conflicting corpus append {key}")
            proposals[key] = proposal
    # Validate all destinations before touching any file; changes are one
    # reviewable batch. Source outbox entries are retained indefinitely.
    updates = {}
    for identity, (target, record) in sorted(proposals.items()):
        raw = updates.get(target, target.read_text(encoding="utf-8"))
        marker = "<!-- corpus-append:" + hashlib.sha256(identity.encode()).hexdigest() + " -->"
        if marker in raw:
            continue
        heading = "## " + record["section"]
        start = raw.find("\n" + heading + "\n")
        if start < 0:
            raise ValueError(f"{target}: missing {heading}")
        # `start` is the newline before the heading. Search from the heading's
        # own terminating newline so an immediately following `## ` heading is
        # the end of this section, not missed until end of file.
        end = raw.find("\n## ", start + len(heading) + 1)
        if end < 0:
            end = len(raw)
        # JSON keeps human text as data; escape fences and HTML delimiters.
        payload = json.dumps(record["entry"], indent=2, sort_keys=True, ensure_ascii=True).replace("`", "\\u0060").replace("<", "\\u003c").replace(">", "\\u003e")
        addition = f"\n{marker}\n```json\n{payload}\n```\n"
        updates[target] = raw[:end].rstrip() + "\n" + addition + raw[end:]
    for target, content in updates.items():
        target.write_text(content, encoding="utf-8")
        print(f"materialized {target.relative_to(repo)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--corpus", default="docs/agents/corpus")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--records", type=Path, action="append", default=[], help="materialize system outbox records from task.show history JSON")
    args = parser.parse_args()
    repo = args.repo_root.resolve()
    corpus = repo / args.corpus
    if not corpus.resolve().is_relative_to(repo) or corpus.is_symlink():
        parser.error("corpus must stay inside the repository")
    try:
        if args.records:
            if args.check:
                parser.error("--check cannot materialize appends")
            materialize(repo, corpus, args.records, corpus_documents(corpus))
        generate_index(corpus, args.check)
    except (ValueError, OSError, yaml.YAMLError) as error:
        print(f"agent-corpus: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
