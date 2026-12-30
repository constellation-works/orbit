// Report the Rust syntax spans needed by the Python style rules.
"use strict";

const path = require("node:path");
const readline = require("node:readline");
const { Language, Parser } = require("./vendor/web-tree-sitter.cjs");

function spans(tree, source) {
    const trivia = [];
    const items = [];
    const uses = [];
    const macros = [];

    function visit(node, parentType) {
        const { type, startIndex: start, endIndex: end } = node;
        if (type === "line_comment" || type === "block_comment" || type === "shebang") {
            let kind = type === "block_comment" ? "block" : "line";
            if (node.childForFieldName("inner")) {
                kind = "inner_doc";
            } else if (node.childForFieldName("outer")) {
                kind = "outer_doc";
            }
            // The grammar includes the newline in doc line comments.
            const stop = type === "line_comment" && source[end - 1] === "\n" ? end - 1 : end;
            trivia.push([start, stop, kind]);
            return;
        }
        if (type === "string_literal" || type === "raw_string_literal" || type === "char_literal") {
            trivia.push([start, end, type === "char_literal" ? "char" : "string"]);
            return;
        }
        if (type === "use_declaration" && !node.hasError) {
            uses.push([start, end]);
        } else if (type === "macro_definition" || splitMacroDefinition(node)) {
            macros.push([start, end]);
        } else if (type === "token_tree") {
            for (const nested of nestedMacroDefinition(node)) {
                macros.push(nested);
            }
        }
        if (start < end && (parentType === "source_file" || parentType === "declaration_list") &&
            type !== "attribute_item" && type !== "inner_attribute_item" && !node.hasError) {
            items.push([start, end]);
        }
        for (const child of node.namedChildren) {
            visit(child, type);
        }
    }

    visit(tree.rootNode, null);
    return { trivia, items, uses, macros };
}

function splitMacroDefinition(node) {
    // Rust permits trivia before `!`. The grammar treats `macro_rules!`
    // as one token and recovers the split spelling as an invocation whose
    // extra identifier (the macro name) is wrapped in an ERROR node.
    return node.type === "macro_invocation" && node.hasError &&
        node.childForFieldName("macro")?.text === "macro_rules" &&
        node.namedChildren.some((child) => child.isError && child.namedChild(0)?.type === "identifier");
}

function nestedMacroDefinition(node) {
    // Macro invocation bodies are token trees, so a macro_rules! nested in one
    // has no macro_definition node. Recognize each direct token sequence while
    // the outer visit still walks nested token trees recursively.
    const children = node.children;
    const found = [];
    const next = (index) => {
        let cursor = index + 1;
        while (cursor < children.length &&
            (children[cursor].type === "line_comment" || children[cursor].type === "block_comment")) {
            cursor++;
        }
        return cursor;
    };
    for (let index = 0; index < children.length; index++) {
        const keyword = children[index];
        if (keyword.type !== "identifier" || keyword.text !== "macro_rules") {
            continue;
        }
        const bangIndex = next(index);
        const nameIndex = next(bangIndex);
        const bodyIndex = next(nameIndex);
        // The grammar gives the contextual keywords `union` and `default`
        // and the primitive type names (`u32`, `str`, ...) their own token
        // types; rustc accepts each of them as a macro name.
        const nameType = children[nameIndex]?.type;
        if (children[bangIndex]?.type === "!" &&
            (nameType === "identifier" || nameType === "union" || nameType === "default" ||
                nameType === "primitive_type") &&
            children[bodyIndex]?.type === "token_tree") {
            found.push([keyword.startIndex, children[bodyIndex].endIndex]);
            index = bodyIndex;
        }
    }
    return found;
}

async function main() {
    await Parser.init();
    const parser = new Parser();
    parser.setLanguage(await Language.load(path.join(__dirname, "vendor/tree-sitter-rust.wasm")));
    const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
    for await (const request of input) {
        const source = JSON.parse(request);
        const tree = parser.parse(source);
        try {
            process.stdout.write(JSON.stringify(spans(tree, source)) + "\n");
        } finally {
            tree.delete();
        }
    }
    parser.delete();
}

main().catch((error) => {
    console.error(error);
    process.exitCode = 1;
    process.stdin.destroy();
});
