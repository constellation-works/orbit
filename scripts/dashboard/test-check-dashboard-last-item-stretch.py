#!/usr/bin/env python3
"""Regression checks for the Task detail last-item stretch guard."""

import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent
CHECKER = SCRIPTS / "check-dashboard-last-item-stretch.py"
CHECKER_SPEC = importlib.util.spec_from_file_location("stretch_checker", CHECKER)
CHECKER_MODULE = importlib.util.module_from_spec(CHECKER_SPEC)
sys.modules[CHECKER_SPEC.name] = CHECKER_MODULE
CHECKER_SPEC.loader.exec_module(CHECKER_MODULE)


class DashboardLastItemStretchTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        css = self.root / "crates/orbit-web/assets/dashboard/css"
        css.mkdir(parents=True)
        self.task_detail = css / "task-detail.css"
        self.task_detail.write_text(
            ".comments-panel .comment-thread { display: flex; flex-direction: column; }\n"
            ".comments-panel .comment-thread > .comment-card { flex: none; }\n"
            ".row-detail .ac-list { display: flex; flex-direction: column; }\n"
            ".row-detail .ac-list > li { flex: none; }\n"
            ".row-detail .file-list { display: flex; flex-direction: column; }\n"
            ".row-detail .file-list > li { flex: none; }\n"
            ".task-run-list { display: flex; flex-direction: column; }\n"
            ".task-run { flex: none; }\n"
            ".readiness-list { display: flex; flex-direction: column; }\n"
            ".readiness-gap { flex: none; }\n"
            ".history-kv-list { display: flex; flex-direction: column; }\n"
            ".history-kv-list > * { flex: none; }\n"
            ".comment-outline { display: flex; flex-direction: column; }\n"
            ".comment-outline-link { flex: none; }\n"
            ".artifacts-list { display: grid; align-content: start; }\n"
            ".decision-answered-list { display: grid; align-content: start; }\n"
            ".decision-answers { display: grid; align-content: start; }\n"
            ".decision-fields { display: grid; align-content: start; }\n"
            ".decision-requests { display: grid; align-content: start; }\n"
            ".human-task-steps { display: grid; align-content: start; }\n"
            ".owed-criteria { display: grid; align-content: start; }\n"
            ".why-stuck-rows { display: grid; align-content: start; }\n"
            ".why-stuck-checks { display: grid; align-content: start; }\n"
            ".task-detail-pane .task-detail { flex: 1 0 auto; }\n"
            ".task-detail-body { flex: 1 1 auto; overflow-y: auto; }\n"
            ".field-editor-input { height: 100%; }\n"
            ".chart-frame { flex: 1; }\n",
            encoding="utf-8",
        )
        components = css / "components.css"
        components.write_text(".card { padding: 12px; }\n", encoding="utf-8")

    def test_class_tokens_include_qualified_and_chained_classes_without_decimals(self):
        cases = (
            ("div.comment-card", {"comment-card"}),
            ("div.card", {"card"}),
            (".foo.task-run", {"foo", "task-run"}),
            (".extra.history-kv-item", {"extra", "history-kv-item"}),
            (".history-kv-item.history-kv-note", {"history-kv-item", "history-kv-note"}),
            ("div.card:nth-child(1.5)", {"card"}),
        )
        for selector, expected in cases:
            with self.subTest(selector=selector):
                self.assertEqual(CHECKER_MODULE.class_names(selector), expected)
                self.assertEqual(CHECKER_MODULE.positive_class_names(selector), expected)

    def test_rejects_tag_qualified_and_chained_growth_selectors(self):
        cases = (
            (
                self.task_detail,
                ".comments-panel .comment-thread > div.comment-card { flex: 1; }\n",
                "lets a stacked item",
            ),
            (
                self.task_detail,
                ".task-run-list > .foo.task-run { flex: 1; }\n",
                "lets a stacked item",
            ),
            (
                self.task_detail,
                ".history-kv-list > .extra.history-kv-item { flex: 1; }\n",
                "lets a stacked item",
            ),
            (
                self.root / "crates/orbit-web/assets/dashboard/css/components.css",
                "div.card { flex: 1; }\n",
                "lets comment cards grow",
            ),
        )
        for path, rule, expected_error in cases:
            with self.subTest(rule=rule):
                original = path.read_text(encoding="utf-8")
                path.write_text(original + rule, encoding="utf-8")
                try:
                    result = self.run_guard()
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn(expected_error, result.stderr)
                finally:
                    path.write_text(original, encoding="utf-8")

    def run_guard(self):
        return subprocess.run(
            [sys.executable, str(CHECKER), "--root", str(self.root)],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_accepts_content_sized_stacks_and_parent_filling_regions(self):
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("keep content-sized items", result.stdout)

    def test_rejects_growth_on_each_task_detail_flex_stack(self):
        growth_rules = (
            ".comments-panel .comment-thread > .comment-card:last-child { flex: 1; }\n",
            ".row-detail .ac-list > li:last-child { flex-grow: 1; }\n",
            ".row-detail .file-list > li:last-child { flex: 1 1 auto; }\n",
            ".task-run-list > .task-run:last-child { flex-grow: 1; }\n",
            ".readiness-list > .readiness-gap:last-child { flex: auto; }\n",
            ".history-kv-list > *:last-child { flex: 1; }\n",
            ".history-kv-list > .history-kv-item { flex-grow: 1; }\n",
            ".history-kv-list .history-kv-item { flex: 1; }\n",
            ".comment-outline > .comment-outline-link:last-child { flex-grow: 1; }\n",
        )
        for rule in growth_rules:
            with self.subTest(rule=rule):
                original = self.task_detail.read_text(encoding="utf-8")
                try:
                    self.task_detail.write_text(original + rule, encoding="utf-8")
                    result = self.run_guard()
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn("lets a stacked item", result.stderr)
                finally:
                    self.task_detail.write_text(original, encoding="utf-8")

    def test_accepts_item_descendant_growth_but_rejects_item_growth(self):
        descendant_rules = (
            ".comments-panel .comment-thread > .comment-card .comment-actions { flex: 1; }\n",
            ".comments-panel .comment-thread > .comment-card .comment-actions { flex-grow: 1; }\n",
            ".comment-card::before { height: 2px; }\n",
        )
        for rule in descendant_rules:
            with self.subTest(rule=rule):
                original = self.task_detail.read_text(encoding="utf-8")
                self.task_detail.write_text(original + rule, encoding="utf-8")
                result = self.run_guard()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.task_detail.write_text(original, encoding="utf-8")

        original = self.task_detail.read_text(encoding="utf-8")
        self.task_detail.write_text(
            original + ".comments-panel .comment-thread > .comment-card:last-child { flex: 1; }\n",
            encoding="utf-8",
        )
        try:
            result = self.run_guard()
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("lets a stacked item", result.stderr)
        finally:
            self.task_detail.write_text(original, encoding="utf-8")

    def test_accepts_growth_inside_history_items(self):
        descendant_rules = (
            ".history-kv-list > .history-kv-item .history-kv-value { flex: 1; }\n",
            ".history-kv-list .history-kv-value { flex-grow: 1; }\n",
            ".history-kv-list strong:not(.history-kv-item) { flex: 1; }\n",
            ".history-kv-list strong:not(.history-kv-item) { flex-grow: 1; }\n",
        )
        for rule in descendant_rules:
            with self.subTest(rule=rule):
                original = self.task_detail.read_text(encoding="utf-8")
                self.task_detail.write_text(original + rule, encoding="utf-8")
                result = self.run_guard()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.task_detail.write_text(original, encoding="utf-8")

        original = self.task_detail.read_text(encoding="utf-8")
        self.task_detail.write_text(
            original + ".history-kv-list .history-kv-item { flex: 1; }\n",
            encoding="utf-8",
        )
        try:
            result = self.run_guard()
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("lets a stacked item", result.stderr)
        finally:
            self.task_detail.write_text(original, encoding="utf-8")

    def test_rejects_n_plus_k_child_on_star_stack(self):
        n_plus_k_rules = (
            ".history-kv-list > :nth-last-child(n+1) { flex: 1; }\n",
            ".history-kv-list > :nth-last-child(n + 1) { flex-grow: 1; }\n",
        )
        for rule in n_plus_k_rules:
            with self.subTest(rule=rule):
                original = self.task_detail.read_text(encoding="utf-8")
                try:
                    self.task_detail.write_text(original + rule, encoding="utf-8")
                    result = self.run_guard()
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn("lets a stacked item", result.stderr)
                finally:
                    self.task_detail.write_text(original, encoding="utf-8")

    def test_rejects_growth_and_fixed_height_on_div_history_children(self):
        rules = (
            ".history-kv-list > div { flex: 1; }\n",
            ".history-kv-list > div:last-child { flex-grow: 1; }\n",
            ".history-kv-list > div:nth-last-child(1) { height: 200px; }\n",
            ".history-kv-list > .history-kv-item + div:last-child { flex: 1; }\n",
            ".history-kv-list > div.history-kv-item { flex: 1; }\n",
        )
        original = self.task_detail.read_text(encoding="utf-8")
        for rule in rules:
            with self.subTest(rule=rule):
                self.task_detail.write_text(original + rule, encoding="utf-8")
                try:
                    result = self.run_guard()
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertTrue(
                        "lets a stacked item" in result.stderr
                        or "gives a stacked item a fixed height" in result.stderr,
                        result.stdout + result.stderr,
                    )
                finally:
                    self.task_detail.write_text(original, encoding="utf-8")

    def test_rejects_zero_growth_scoped_to_unmatched_history_children(self):
        # Rendered history items are div.history-kv-item, so a zero-growth rule
        # scoped to other elements or classes never styles the items.
        baseline = ".history-kv-list > * { flex: none; }\n"
        original = self.task_detail.read_text(encoding="utf-8")
        self.assertIn(baseline, original)
        unmatched_rules = (
            ".history-kv-list > em { flex: none; }\n",
            ".history-kv-list > em:last-child { flex-grow: 0; }\n",
            ".history-kv-list > .history-kv-note { flex: none; }\n",
            ".history-kv-list > div.history-kv-note { flex: none; }\n",
            ".history-kv-list > .history-kv-item.history-kv-note { flex: none; }\n",
        )
        for rule in unmatched_rules:
            with self.subTest(rule=rule):
                self.task_detail.write_text(original.replace(baseline, rule), encoding="utf-8")
                try:
                    result = self.run_guard()
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn("items need an explicit flex:none or flex-grow:0 rule", result.stderr)
                finally:
                    self.task_detail.write_text(original, encoding="utf-8")

        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_keeps_sibling_chain_for_stack_items(self):
        original = self.task_detail.read_text(encoding="utf-8")
        self.task_detail.write_text(
            original + ".comments-panel .comment-thread > .comment-card + .comment-card:last-child { flex: 1; }\n",
            encoding="utf-8",
        )
        try:
            result = self.run_guard()
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("lets a stacked item", result.stderr)
        finally:
            self.task_detail.write_text(original, encoding="utf-8")

        sibling_non_item = ".comments-panel .comment-thread > .comment-card + .comment-actions { flex: 1; }\n"
        self.task_detail.write_text(original + sibling_non_item, encoding="utf-8")
        try:
            result = self.run_guard()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        finally:
            self.task_detail.write_text(original, encoding="utf-8")

    def test_descendant_alignment_does_not_align_the_grid(self):
        source = self.task_detail.read_text(encoding="utf-8")
        self.task_detail.write_text(source.replace(
            ".artifacts-list { display: grid; align-content: start; }",
            ".artifacts-list { display: grid; }\n.artifacts-list > .row { align-content: start; }",
        ), encoding="utf-8")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(".artifacts-list needs align-content:start", result.stderr)

    def test_last_position_pseudos_do_not_bypass_the_growth_guard(self):
        original = self.task_detail.read_text(encoding="utf-8")
        for selector in (".row-detail .ac-list > :nth-last-child(1)",
                         ".comments-panel .comment-thread > *:nth-last-child(1)",
                         ".comments-panel .comment-thread > *:last-of-type"):
            with self.subTest(selector=selector):
                self.task_detail.write_text(original + f"{selector} {{ flex: 1; }}\n", encoding="utf-8")
                result = self.run_guard()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn(f"{selector} lets a stacked item", result.stderr)

    def test_descendant_end_item_selectors_do_not_bypass_the_growth_guard(self):
        original = self.task_detail.read_text(encoding="utf-8")
        stacks = (".comments-panel .comment-thread", ".row-detail .ac-list", ".row-detail .file-list",
                  ".task-run-list", ".readiness-list", ".history-kv-list", ".comment-outline")
        for stack in stacks:
            for end in (":last-child", "*:last-child", ":nth-last-child(1)", "*:last-of-type", "*"):
                selector = f"{stack} {end}"
                with self.subTest(selector=selector):
                    self.task_detail.write_text(original + f"{selector} {{ flex: 1; }}\n", encoding="utf-8")
                    result = self.run_guard()
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn(f"{selector} lets a stacked item", result.stderr)
        # Below an item, or past an intervening element, the target is not a stack item.
        for selector in (".task-run-list > .task-run :last-child",
                         ".task-run-list .task-run-note :last-child",
                         ".comments-panel .comment-thread > .comment-card *:last-child"):
            with self.subTest(selector=selector):
                self.task_detail.write_text(original + f"{selector} {{ flex: 1; }}\n", encoding="utf-8")
                result = self.run_guard()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.task_detail.write_text(original, encoding="utf-8")

    def test_has_descendant_classes_do_not_hide_end_item_stretch(self):
        original = self.task_detail.read_text(encoding="utf-8")
        selectors = (
            ".task-run-list :last-child:has(.task-run-error)",
            ".task-run-list *:has(.task-run-error)",
            ".task-run-list :last-child:has(:not(.task-run-error))",
            ".row-detail .file-list :last-child:has(.cf-row)",
            ".comments-panel .comment-thread :last-child:has(.comment-body)",
            # :has(...) before a trailing pseudo-class still leaves a bare end-item compound.
            ".task-run-list *:has(.task-run-error):last-child",
            ".task-run-list :last-child:has(.task-run-error):hover",
            ".task-run-list :has(.task-run-error):nth-last-child(1)",
            ".comments-panel .comment-thread :last-child:has(.comment-body):not(.pinned)",
        )
        declarations = (
            ("flex: 1", "lets a stacked item"),
            ("height: 8rem", "gives a stacked item a fixed height"),
        )
        for selector in selectors:
            for declaration, expected_error in declarations:
                with self.subTest(selector=selector, declaration=declaration):
                    self.task_detail.write_text(
                        original + f"{selector} {{ {declaration}; }}\n",
                        encoding="utf-8",
                    )
                    try:
                        result = self.run_guard()
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertIn(expected_error, result.stderr)
                    finally:
                        self.task_detail.write_text(original, encoding="utf-8")

    def test_rejects_direct_child_has_growth_and_fixed_height(self):
        original = self.task_detail.read_text(encoding="utf-8")
        selectors = (
            ".task-run-list > *:has(.task-run-error)",
            ".history-kv-list > *:has(.cf-row)",
            ".history-kv-list > div:has(.cf-row)",
            ".row-detail .ac-list > *:has(.ac-row)",
        )
        declarations = (
            ("flex: 1", "lets a stacked item"),
            ("height: 8rem", "gives a stacked item a fixed height"),
        )
        for selector in selectors:
            for declaration, expected_error in declarations:
                with self.subTest(selector=selector, declaration=declaration):
                    self.task_detail.write_text(
                        original + f"{selector} {{ {declaration}; }}\n",
                        encoding="utf-8",
                    )
                    try:
                        result = self.run_guard()
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertIn(expected_error, result.stderr)
                    finally:
                        self.task_detail.write_text(original, encoding="utf-8")

    def test_has_inner_classes_are_not_subject_classes(self):
        # Grid: a :has(...) argument naming the container does not align it.
        source = self.task_detail.read_text(encoding="utf-8")
        self.task_detail.write_text(
            source.replace(
                ".artifacts-list { display: grid; align-content: start; }",
                ".artifacts-list { display: grid; }\n.other:has(.artifacts-list) { align-content: start; }",
            ),
            encoding="utf-8",
        )
        try:
            result = self.run_guard()
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn(".artifacts-list needs align-content:start", result.stderr)
        finally:
            self.task_detail.write_text(source, encoding="utf-8")

        # Flex: a non-item subject with the item class only inside :has(...)
        # targets something inside the subject, not a stacked item.
        original = self.task_detail.read_text(encoding="utf-8")
        non_subject_rules = (
            ".task-run-list .task-run-note:has(.task-run) { flex: 1; }\n",
            ".task-run-list > .task-run-note:has(.task-run) { flex: 1; }\n",
        )
        for rule in non_subject_rules:
            with self.subTest(rule=rule):
                self.task_detail.write_text(original + rule, encoding="utf-8")
                try:
                    result = self.run_guard()
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                finally:
                    self.task_detail.write_text(original, encoding="utf-8")

        # Card: a non-card subject with .card only inside :has(...) is not a card.
        components = self.root / "crates/orbit-web/assets/dashboard/css/components.css"
        components.write_text(".chip:has(.card) { flex: 1; }\n", encoding="utf-8")
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        # Positive controls: the subject class outside :has(...) still counts.
        components.write_text(".card:has(.chip) { flex: 1; }\n", encoding="utf-8")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("lets comment cards grow", result.stderr)
        components.write_text(".card { padding: 12px; }\n", encoding="utf-8")

        self.task_detail.write_text(
            original + ".task-run-list .task-run:has(.task-run-note) { flex: 1; }\n",
            encoding="utf-8",
        )
        try:
            result = self.run_guard()
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("lets a stacked item", result.stderr)
        finally:
            self.task_detail.write_text(original, encoding="utf-8")

    def test_filtered_descendant_end_item_distinguishes_run_items(self):
        original = self.task_detail.read_text(encoding="utf-8")
        cases = (
            (".task-run-list :nth-last-child(1 of .task-run-error)", "height: 8rem", 0),
            (".task-run-list :nth-last-child(1 of .task-run)", "height: 8rem", 1),
            (".task-run-list :last-child", "flex: 1", 1),
            (".task-run-list :nth-last-child(1)", "flex: 1", 1),
        )
        for selector, declaration, expected in cases:
            with self.subTest(selector=selector):
                self.task_detail.write_text(original + f"{selector} {{ {declaration}; }}\n", encoding="utf-8")
                result = self.run_guard()
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                if expected:
                    self.assertIn(selector, result.stderr)
        self.task_detail.write_text(original, encoding="utf-8")

    def test_negated_grid_class_does_not_provide_alignment(self):
        original = self.task_detail.read_text(encoding="utf-8")
        original = original.replace(".artifacts-list { display: grid; align-content: start; }",
                                    ".artifacts-list { display: grid; }")
        self.task_detail.write_text(
            original + ".other:not(.artifacts-list,.unrelated) { align-content: start; }\n",
            encoding="utf-8",
        )
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(".artifacts-list needs align-content:start", result.stderr)

    def test_rejects_shared_card_growth_and_grid_row_stretch(self):
        components = self.root / "crates/orbit-web/assets/dashboard/css/components.css"
        components.write_text(".card { flex-grow: 1; }\n", encoding="utf-8")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("lets comment cards grow", result.stderr)

        components.write_text(".card { padding: 12px; }\n.card .card-body { flex: 1; }\n", encoding="utf-8")
        original = self.task_detail.read_text(encoding="utf-8")
        self.task_detail.write_text(
            original + ".decision-requests { align-content: stretch; grid-auto-rows: 1fr; }\n",
            encoding="utf-8",
        )
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("lets grid rows stretch", result.stderr)
        self.assertIn("fills a stacked grid row", result.stderr)

    def test_rejects_flexible_rows_declared_apart_from_display_and_alignment(self):
        original = self.task_detail.read_text(encoding="utf-8")
        split_rows = (
            ".decision-requests { grid-auto-rows: 1fr; min-height: 20rem; }\n",
            ".decision-answers { grid-template-rows: 1fr; min-height: 20rem; }\n",
        )
        for rule in split_rows:
            with self.subTest(rule=rule):
                self.task_detail.write_text(original + rule, encoding="utf-8")
                result = self.run_guard()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("fills a stacked grid row", result.stderr)

        self.task_detail.write_text(
            original + ".decision-requests { grid-auto-rows: auto; min-height: 20rem; }\n",
            encoding="utf-8",
        )
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
