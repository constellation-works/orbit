"""Read syntax spans from the offline Tree-sitter Rust parser."""

import atexit
from bisect import bisect_left
from functools import lru_cache
import json
from pathlib import Path
import subprocess


class RustParser:
    """One parser per checker command. Closing stdin lets the child exit."""

    def __init__(self):
        script = Path(__file__).resolve().with_name("parse-rust.cjs")
        self.process = subprocess.Popen(
            ["node", str(script)],
            cwd=script.parent,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )
        atexit.register(self.close)

    def close(self):
        try:
            self.process.stdin.close()
        finally:
            self.process.stdout.close()
            self.process.wait()

    def parse(self, text):
        self.process.stdin.write(json.dumps(text) + "\n")
        self.process.stdin.flush()
        response = self.process.stdout.readline()
        if not response:
            raise RuntimeError("the Tree-sitter Rust parser exited before returning syntax spans")
        return json.loads(response)


@lru_cache(maxsize=1)
def parser():
    return RustParser()


@lru_cache(maxsize=4)
def syntax_spans(text):
    if not text.strip():
        return {"trivia": [], "items": [], "uses": [], "macros": []}

    spans = parser().parse(text)
    if text.isascii():
        return spans
    # The WASM binding returns JavaScript's UTF-16 offsets. Translate before
    # indexing Python strings, where a supplementary character is one column.
    extra = []
    for offset, char in enumerate(text):
        if ord(char) > 0xFFFF:
            extra.append(offset + len(extra) + 1)
    if extra:
        for group in spans.values():
            for span in group:
                span[0] -= bisect_left(extra, span[0])
                span[1] -= bisect_left(extra, span[1])
    return spans
