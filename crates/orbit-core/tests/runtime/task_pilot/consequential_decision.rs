//! Public task-pilot boundary for an undecided consequential decision.
//!
//! One fixture carries both sides of the acceptance check: a description
//! that leaves an ownership or policy choice, or an unenumerated surface a
//! stop rule reaches, and a description whose only open choices are ordinary
//! implementation choices. The incidents are an open ownership policy
//! [ORB-21111], a later resolution of that same choice [ORB-23274], an
//! affirmative "not only ... but also ..." that must still resolve [ORB-23299],
//! a surface the stop rule reaches that the spec did not enumerate
//! [ORB-21174], and a predicative or plural open ownership-policy phrasing
//! that must still hold promotion.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};

use super::Workspace;

fn undecided_consequential_decision_holds_and_ordinary_choice_does_not() {
    let workspace = Workspace::new();

    let ownership = filed(
        &workspace,
        "Choose whether to preserve the current open-task ownership policy. \
         That ownership policy is undecided.",
    );
    let ownership_audit = assess(&workspace, &ownership, json!([]));
    assert_holds(
        &ownership_audit,
        "the ownership policy",
        "ORB-21111: an open ownership-policy choice must hold promotion",
    );
    assert_public_hold(&workspace, &ownership, "the ownership policy");

    let policy = filed(&workspace, "The retry policy is undecided.");
    let policy_audit = assess(&workspace, &policy, json!([]));
    assert_holds(
        &policy_audit,
        "the policy choice",
        "an open policy choice must hold promotion",
    );
    assert_public_hold(&workspace, &policy, "the policy choice");

    let surface = filed(
        &workspace,
        "Stop on any surface difference the difference table does not enumerate. \
         The difference table omits bounded description text.",
    );
    let surface_audit = assess(&workspace, &surface, json!([]));
    assert_holds(
        &surface_audit,
        "bounded description text",
        "ORB-21174: an unenumerated surface the stop rule reaches must hold promotion",
    );
    assert_public_hold(&workspace, &surface, "bounded description text");

    let ordinary = filed(
        &workspace,
        "The implementer chooses the file split, the helper's name and the test placement. \
         The naming policy for tests is an ordinary implementation choice the implementer decides.",
    );
    let ordinary_audit = assess(
        &workspace,
        &ordinary,
        json!([{
            "text": "The file split is an implementer choice.",
            "holds_promotion": false
        }]),
    );
    assert_no_consequential_hold(
        &ordinary_audit,
        "an ordinary implementation choice must not hold promotion",
    );
    let advisory = &ordinary_audit["assessment"]["utility_warnings"][0];
    assert_eq!(advisory["holds_promotion"], false, "{ordinary_audit}");
    assert!(advisory.get("hold").is_none(), "{ordinary_audit}");
    assert_public_clear(&workspace, &ordinary);

    let code_health = filed(
        &workspace,
        "A behavioural difference between copies that this task does not list is a \
         stop-and-report, not a judgement call.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &code_health, json!([])),
        "a stop-and-report that is the specified handling must not hold",
    );
    assert_public_clear(&workspace, &code_health);

    let settled_surface = filed(
        &workspace,
        "Stop on any surface difference the difference table does not enumerate. \
         The difference table omits bounded description text. \
         Any field the table does not name keeps its current behavior and the implementer \
         does not stop for it.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &settled_surface, json!([])),
        "ORB-21174: a surface the spec resolves must not hold",
    );
    assert_public_clear(&workspace, &settled_surface);

    let settled_ownership = filed(
        &workspace,
        "Preserve the current open-task ownership policy.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &settled_ownership, json!([])),
        "ORB-21111: a stated ownership policy must not hold",
    );
    assert_public_clear(&workspace, &settled_ownership);

    let resolved_after_open = filed(
        &workspace,
        "The ownership policy was undecided. Preserve the current ownership policy.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &resolved_after_open, json!([])),
        "ORB-23274: a later preserve of the same ownership policy must not hold",
    );
    assert_public_clear(&workspace, &resolved_after_open);

    let resolved_before_open = filed(
        &workspace,
        "Preserve the current ownership policy. The ownership policy was undecided.",
    );
    assert_holds(
        &assess(&workspace, &resolved_before_open, json!([])),
        "the ownership policy",
        "a resolution before the open marker must not clear the hold",
    );
    assert_public_hold(&workspace, &resolved_before_open, "the ownership policy");

    let negated_resolution = filed(
        &workspace,
        "The ownership policy was undecided. Do not preserve the current ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &negated_resolution, json!([])),
        "the ownership policy",
        "do not preserve must not count as a resolution",
    );
    assert_public_hold(&workspace, &negated_resolution, "the ownership policy");

    let never_resolution = filed(
        &workspace,
        "The ownership policy was undecided. Never preserve the current ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &never_resolution, json!([])),
        "the ownership policy",
        "never preserve must not count as a resolution",
    );
    assert_public_hold(&workspace, &never_resolution, "the ownership policy");

    let adverb_negated_resolution = filed(
        &workspace,
        "The ownership policy was undecided. Do not automatically preserve the current ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &adverb_negated_resolution, json!([])),
        "the ownership policy",
        "do not automatically preserve must not count as a resolution",
    );
    assert_public_hold(
        &workspace,
        &adverb_negated_resolution,
        "the ownership policy",
    );

    // [ORB-25722] Typographic-apostrophe contractions and "no longer" negate too.
    for sentence in [
        "The ownership policy was undecided. Don\u{2019}t preserve the current ownership policy.",
        "The ownership policy was undecided. We won\u{2019}t keep the current ownership policy.",
        "The ownership policy was undecided. No longer preserve the current ownership policy.",
    ] {
        let task = filed(&workspace, sentence);
        assert_holds(
            &assess(&workspace, &task, json!([])),
            "the ownership policy",
            "a negated resolution verb must not count as a resolution",
        );
        assert_public_hold(&workspace, &task, "the ownership policy");
    }

    let never_keep = filed(
        &workspace,
        "The ownership policy was undecided. Never keep the current ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &never_keep, json!([])),
        "the ownership policy",
        "never keep must not count as a resolution",
    );
    assert_public_hold(&workspace, &never_keep, "the ownership policy");

    let adverb_negated_retain = filed(
        &workspace,
        "The ownership policy was undecided. Do not automatically retain the current ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &adverb_negated_retain, json!([])),
        "the ownership policy",
        "do not automatically retain must not count as a resolution",
    );
    assert_public_hold(&workspace, &adverb_negated_retain, "the ownership policy");

    let affirmative_adverb_resolution = filed(
        &workspace,
        "The ownership policy was undecided. Automatically preserve the current ownership policy.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &affirmative_adverb_resolution, json!([])),
        "an affirmative adverbial preserve must still clear the hold",
    );
    assert_public_clear(&workspace, &affirmative_adverb_resolution);

    let not_only_but_also = filed(
        &workspace,
        "The ownership policy was undecided. \
         Not only preserve the current ownership policy but also document it.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &not_only_but_also, json!([])),
        "ORB-23299: not only preserve ... but also ... affirms the ownership policy",
    );
    assert_public_clear(&workspace, &not_only_but_also);

    let different_choice = filed(
        &workspace,
        "The retry policy is undecided. Preserve the current ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &different_choice, json!([])),
        "the policy choice",
        "preserving a different choice must not clear an open policy",
    );
    assert_public_hold(&workspace, &different_choice, "the policy choice");

    let unrelated_policy = filed(
        &workspace,
        "The retry policy is undecided. Preserve the current security policy.",
    );
    assert_holds(
        &assess(&workspace, &unrelated_policy, json!([])),
        "the policy choice",
        "ORB-23288: a different policy must not clear the open retry policy",
    );
    assert_public_hold(&workspace, &unrelated_policy, "the policy choice");

    let resolved_policy = filed(
        &workspace,
        "The retry policy is undecided. Preserve the current retry policy.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &resolved_policy, json!([])),
        "ORB-23288: a later resolution of the same policy must clear its hold",
    );
    assert_public_clear(&workspace, &resolved_policy);

    let split_sentence = filed(
        &workspace,
        "Document the ownership policy. The format is undecided.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &split_sentence, json!([])),
        "an open word in a different sentence from the choice must not hold",
    );
    assert_public_clear(&workspace, &split_sentence);

    let upgraded = filed(
        &workspace,
        "Choose whether to preserve the current open-task ownership policy.",
    );
    let upgraded_audit = assess(
        &workspace,
        &upgraded,
        json!([{
            "text": "The ownership policy can be chosen during implementation.",
            "holds_promotion": false
        }]),
    );
    assert_eq!(
        upgraded_audit["assessment"]["utility_warnings"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "a model advisory that names the decision is stamped, not duplicated: {upgraded_audit}"
    );
    assert_holds(
        &upgraded_audit,
        "the ownership policy",
        "a model advisory on the same open ownership policy must be upgraded to a hold",
    );
    assert_public_hold(&workspace, &upgraded, "the ownership policy");
}

fn unrelated_resolution_cue_does_not_clear_surface_hold() {
    let workspace = Workspace::new();

    // ORB-23275: "retains current" in a sentence that does not mention the
    // unlisted surface must not suppress the hold on the omitted surface.
    let unrelated = filed(
        &workspace,
        "Stop on any surface difference the difference table does not enumerate. \
         The difference table omits bounded description text. \
         The retry timeout retains current behavior.",
    );
    assert_holds(
        &assess(&workspace, &unrelated, json!([])),
        "bounded description text",
        "ORB-23275: an unrelated resolution cue must not clear an unenumerated surface hold",
    );
    assert_public_hold(&workspace, &unrelated, "bounded description text");
}

fn wrapped_stop_and_report_convention_does_not_hold() {
    let workspace = Workspace::new();

    // ORB-25020: the code-health-sweep convention wrapped over two `>` lines
    // is one sentence. Its resolution cue must clear the omitted-surface hold
    // that the stop rule and the "omits" phrase would otherwise raise.
    let wrapped = filed(
        &workspace,
        "Stop on any surface difference the difference table does not enumerate.\n\n\
         > - A behavioural difference between copies that this task does not list is\n\
         >   a stop-and-report, not a judgement call.\n\n\
         The difference table omits bounded description text.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &wrapped, json!([])),
        "ORB-25020: a stop-and-report wrapped across blockquote lines must not hold",
    );
    assert_public_clear(&workspace, &wrapped);
}

fn omitted_subject_stops_at_table_cell_separator() {
    let workspace = Workspace::new();

    // ORB-25039: the omission subject is the table cell that holds the
    // phrase. It must not run across the `|` separator into the next cell.
    let table_row = filed(
        &workspace,
        "Stop on any surface difference the difference table does not enumerate.\n\n\
         | Difference | Kept unchanged |\n\
         |---|---|\n\
         | Retry | the table omits bounded description text | the caller keeps its own copy |",
    );
    let audit = assess(&workspace, &table_row, json!([]));
    assert_holds(
        &audit,
        "bounded description text",
        "ORB-25039: an unenumerated surface in a table row must hold promotion",
    );
    let text = audit["assessment"]["utility_warnings"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("hold finding has no text: {audit}"));
    assert!(
        !text.contains('|') && !text.contains("caller keeps"),
        "ORB-25039: the omission subject must end at its table cell: {text}"
    );
    assert_public_hold(&workspace, &table_row, "bounded description text");
}

fn unprefixed_markdown_table_rows_do_not_share_resolution_cues() {
    let workspace = Workspace::new();

    let table_row = filed(
        &workspace,
        "Stop on any surface difference the difference table does not enumerate.\n\n\
         Difference | Detail\n\
         --- | ---\n\
         The difference table omits bounded description text | unchanged\n\
         Retry | The retry timeout retains current behavior",
    );
    assert_holds(
        &assess(&workspace, &table_row, json!([])),
        "bounded description text",
        "separate markdown table rows must not share an unrelated resolution cue",
    );
}

fn ambiguous_open_markers_hold_ownership() {
    let workspace = Workspace::new();

    // Give up the fork-evidence exception. A following verb can also follow
    // the parameter of an open policy, so ambiguity must keep the hold.
    let quoted = filed(
        &workspace,
        "The replacement list at \
         `crates/orbit-core/assets/skills/orbit-orchestrate/references/run-debugging-no-edit-rerun.md:13\u{2013}37` \
         gives the walk bounds and says undecided fork evidence does not establish candidate ownership.",
    );
    assert_holds(
        &assess(&workspace, &quoted, json!([])),
        "the ownership choice",
        "a following verb alone cannot clear an open-marker hold",
    );
    assert_public_hold(&workspace, &quoted, "the ownership choice");

    let mixed = filed(
        &workspace,
        "Undecided fork evidence does not establish candidate ownership, \
         and the ownership policy is undecided.",
    );
    assert_holds(
        &assess(&workspace, &mixed, json!([])),
        "the ownership policy",
        "a real open ownership policy in the same sentence must still hold",
    );
    assert_public_hold(&workspace, &mixed, "the ownership policy");

    let open_question = filed(
        &workspace,
        "An undecided question is blocking the ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &open_question, json!([])),
        "the ownership policy",
        "an undecided decision noun before a clause verb must still hold",
    );
    assert_public_hold(&workspace, &open_question, "the ownership policy");
}

fn predicative_and_plural_open_policy_phrasing_holds() {
    let workspace = Workspace::new();

    let left_until = filed(
        &workspace,
        "The ownership policy was left undecided until the team can agree.",
    );
    assert_holds(
        &assess(&workspace, &left_until, json!([])),
        "the ownership policy",
        "predicative undecided before a subordinate clause must hold",
    );
    assert_public_hold(&workspace, &left_until, "the ownership policy");

    let still_because = filed(
        &workspace,
        "Leave the ownership policy still undecided because callers will decide.",
    );
    assert_holds(
        &assess(&workspace, &still_because, json!([])),
        "the ownership policy",
        "an adverb between the policy noun and undecided must still hold",
    );
    assert_public_hold(&workspace, &still_because, "the ownership policy");

    let left_while = filed(
        &workspace,
        "The retry policy is left unsettled while callers can choose.",
    );
    assert_holds(
        &assess(&workspace, &left_while, json!([])),
        "the policy choice",
        "predicative unsettled before a subordinate clause must hold",
    );
    assert_public_hold(&workspace, &left_while, "the policy choice");

    let plural = filed(
        &workspace,
        "Undecided policies are blocking the ownership policy.",
    );
    assert_holds(
        &assess(&workspace, &plural, json!([])),
        "the ownership policy",
        "plural policies before a clause verb must still hold",
    );
    assert_public_hold(&workspace, &plural, "the ownership policy");
}

fn open_ownership_and_policy_choices_hold_when_a_verb_follows() {
    let workspace = Workspace::new();
    for (description, decision) in [
        (
            "The undecided retry limit is the last open question in the retry policy.",
            "the policy choice",
        ),
        (
            "We left ownership of retries unsettled pending a vote that will decide it.",
            "the ownership choice",
        ),
        (
            "The retention policy has two undecided parameters that must be set before launch.",
            "the policy choice",
        ),
        (
            "We left ownership of retries unsettled today until the team can agree.",
            "the ownership choice",
        ),
        (
            "The retention policy has two undecided parameters before launch that must be set.",
            "the policy choice",
        ),
        (
            "The retry policy, still unsettled pending a vote that will decide it.",
            "the policy choice",
        ),
        (
            "The retry policy: only unsettled parameters will block launch.",
            "the policy choice",
        ),
        (
            "The retry and timeout policies remain undecided.",
            "the policy choice",
        ),
        (
            "The retry policy is undecided, so no policies are enabled yet.",
            "the policy choice",
        ),
    ] {
        let task = filed(&workspace, description);
        assert_holds(&assess(&workspace, &task, json!([])), decision, description);
        assert_public_hold(&workspace, &task, decision);
    }

    let negated = "No policies are undecided.";
    let task = filed(&workspace, negated);
    assert_no_consequential_hold(&assess(&workspace, &task, json!([])), negated);
    assert_public_clear(&workspace, &task);
}

fn snake_case_identifiers_are_one_word() {
    let workspace = Workspace::new();

    // F2026-12-666: the two sentences that held ORB-44718 only name Rust
    // identifiers. Each identifier is one word, so neither its parts nor
    // the parts of `unsettled_polls` form an open policy choice.
    let identifiers = filed(
        &workspace,
        "Keep `evaluate_unreported_policy_err` aligned with the `unsettled_polls` count. \
         Both `policy_observation` and `observed_policy` feed the same `unsettled_polls` tally.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &identifiers, json!([])),
        "F2026-12-666: snake_case identifiers alone must not form an open policy choice",
    );
    assert_public_clear(&workspace, &identifiers);

    // The same prose words next to punctuation still hold: a backtick, a
    // hyphen or a quote mark is a boundary, and code spans are not skipped.
    for (description, decision) in [
        ("The `retry policy` is undecided.", "the policy choice"),
        ("The retry-policy is undecided.", "the policy choice"),
        ("The \"retry policy\" is undecided.", "the policy choice"),
    ] {
        let task = filed(&workspace, description);
        assert_holds(&assess(&workspace, &task, json!([])), decision, description);
        assert_public_hold(&workspace, &task, decision);
    }

    // An open choice in a sentence that also names a snake_case identifier
    // still holds: only the identifier's parts stop matching.
    let mixed = filed(
        &workspace,
        "`unsettled_polls` keeps counting while the retry policy is undecided.",
    );
    assert_holds(
        &assess(&workspace, &mixed, json!([])),
        "the policy choice",
        "an open retry policy beside a snake_case identifier must still hold",
    );
    assert_public_hold(&workspace, &mixed, "the policy choice");

    for description in [
        "The retry policy is undecided. The retry policy calls `keep_current`.",
        "The retry policy is undecided. In `policy_cache`, the retry policy calls `keep_current`.",
        "The retry policy is undecided. The retry policy calls `should_keep`.",
    ] {
        let task = filed(&workspace, description);
        assert_holds(
            &assess(&workspace, &task, json!([])),
            "the policy choice",
            description,
        );
        assert_public_hold(&workspace, &task, "the policy choice");
    }

    let resolved = filed(
        &workspace,
        "The retry policy is undecided. In `policy_cache`, keep the retry policy.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &resolved, json!([])),
        "prose keep resolves the policy",
    );
    assert_public_clear(&workspace, &resolved);
}

fn underscore_emphasis_keeps_the_hold_and_snake_case_stays_one_word() {
    let workspace = Workspace::new();

    // [ORB-45104] An underscore that emphasizes a policy noun or an open marker
    // is Markdown emphasis, not part of the word, so it holds like plain prose.
    for (description, decision) in [
        ("The _retry policy_ is undecided.", "the policy choice"),
        (
            "The _ownership policy_ is undecided.",
            "the ownership policy",
        ),
        ("The retry policy is _undecided_.", "the policy choice"),
        ("The retry policy is __undecided__.", "the policy choice"),
        ("The *retry policy* is undecided.", "the policy choice"),
        ("The retry policy is not _decided_.", "the policy choice"),
    ] {
        let task = filed(&workspace, description);
        assert_holds(&assess(&workspace, &task, json!([])), decision, description);
        assert_public_hold(&workspace, &task, decision);
    }

    // Controls: a genuine resolution of the same choice still clears, emphasis
    // around a resolution verb counts as the verb, and a snake_case identifier
    // inside emphasis stays one word that names no policy.
    for description in [
        "The _retry policy_ is undecided. Preserve the current _retry policy_.",
        "The __retry policy__ is undecided. Preserve the current retry policy.",
        "The retry policy is undecided. _Keep_ the retry policy.",
        "_policy_cache_ is undecided.",
        // [ORB-45324] A negation reads the same with any part of it emphasized.
        "The retry policy is not undecided.",
        "The retry policy is not _undecided_.",
        "The retry policy is not __undecided__.",
        "The retry policy is _not_ undecided.",
        "The retry policy is _not undecided_.",
        "No _policies_ are undecided.",
    ] {
        let task = filed(&workspace, description);
        assert_no_consequential_hold(&assess(&workspace, &task, json!([])), description);
        assert_public_clear(&workspace, &task);
    }

    // A different choice named in emphasis still holds after an unrelated
    // resolution, so the identity comparison is not loosened by the fix.
    let different = filed(
        &workspace,
        "The _retry policy_ is undecided. Preserve the current _security policy_.",
    );
    assert_holds(
        &assess(&workspace, &different, json!([])),
        "the policy choice",
        "a different policy in emphasis must not clear the open retry policy",
    );
    assert_public_hold(&workspace, &different, "the policy choice");
}

fn inline_code_edge_underscores_are_literal() {
    let workspace = Workspace::new();

    // [ORB-45323] In inline code a leading or trailing underscore belongs to the
    // identifier, so it supplies no policy noun and no open marker.
    for description in [
        "The name of the `_policy` helper is undecided.",
        "The name of the `policy_` helper is undecided.",
        "The name of the ``__policy__`` helper is undecided.",
        "The name of the `self._policy` helper is undecided.",
        "The name of the `_ownership` helper is undecided.",
        "The retry policy has a metadata field named `_undecided`.",
        "The retry policy has a metadata field named `undecided_`.",
    ] {
        let task = filed(&workspace, description);
        assert_no_consequential_hold(&assess(&workspace, &task, json!([])), description);
        assert_public_clear(&workspace, &task);
    }

    // Nor does it resolve or rename a choice. Emphasis around code, or beside a
    // backtick that opens no span in its block, is still emphasis.
    for description in [
        "The retry policy is undecided. The retry policy has a metadata field named `_keep`.",
        "The retry policy is undecided. The retry policy has a metadata field named `keep_`.",
        "The retry policy is undecided. The retry policy reads `self._keep`.",
        "The retry policy is undecided. Preserve the current `_retry` policy.",
        "The _`retry policy`_ is _undecided_.",
        "Press the ` key.\n\nThe _retry policy_ is _undecided_ beside `x`.",
        "An escaped \\` leaves the _retry policy_ _undecided_ beside `x`.",
    ] {
        let task = filed(&workspace, description);
        assert_holds(
            &assess(&workspace, &task, json!([])),
            "the policy choice",
            description,
        );
        assert_public_hold(&workspace, &task, "the policy choice");
    }

    for description in [
        "The retry policy is undecided. The retry policy names `_keep`. Keep the retry policy.",
        "The `_retry` policy is undecided. Preserve the current `_retry` policy.",
    ] {
        let task = filed(&workspace, description);
        assert_no_consequential_hold(&assess(&workspace, &task, json!([])), description);
        assert_public_clear(&workspace, &task);
    }
}

fn markdown_boundaries_and_literal_underscores_preserve_policy_holds() {
    let workspace = Workspace::new();

    // Criterion 1: literal underscores in inline-code modifiers stay distinct from digits.
    for description in [
        "The `retry_ policy` is undecided. Preserve the current `retry0 policy`.",
        "The `_retry policy` is undecided. Preserve the current `0retry policy`.",
    ] {
        let task = filed(&workspace, description);
        assert_holds(
            &assess(&workspace, &task, json!([])),
            "the policy choice",
            description,
        );
        assert_public_hold(&workspace, &task, "the policy choice");
    }
    let same_edge_underscore = filed(
        &workspace,
        "The `retry_ policy` is undecided. Preserve the current `retry_ policy`.",
    );
    assert_no_consequential_hold(
        &assess(&workspace, &same_edge_underscore, json!([])),
        "resolving the same `retry_ policy` must clear its hold",
    );
    assert_public_clear(&workspace, &same_edge_underscore);

    // Criterion 2: fenced code blocks isolate literal backticks from following prose.
    for description in [
        "~~~text\nA literal ` delimiter.\n~~~\nThe retry policy is _undecided_ beside `example`.",
        "```text\nA literal ` delimiter.\n```\nThe retry policy is _undecided_ beside `example`.",
        "```text\nA literal ` delimiter.\n\nMore code.\n```\nThe retry policy is _undecided_ beside `example`.",
        "````markdown\n```text\nA literal ` delimiter.\n```\n````\nThe retry policy is _undecided_ beside `example`.",
    ] {
        let task = filed(&workspace, description);
        assert_holds(
            &assess(&workspace, &task, json!([])),
            "the policy choice",
            description,
        );
        assert_public_hold(&workspace, &task, "the policy choice");
    }

    // Criterion 3: separately backticked modifiers stay distinct and match when equal.
    for description in [
        "The `retry_` policy is undecided. Preserve the current `cache_` policy.",
        "The `retry_` policy is undecided. Preserve the current `retry0` policy.",
        "The `retry` policy is undecided. Preserve the current `cache` policy.",
    ] {
        let task = filed(&workspace, description);
        assert_holds(
            &assess(&workspace, &task, json!([])),
            "the policy choice",
            description,
        );
        assert_public_hold(&workspace, &task, "the policy choice");
    }
    for description in [
        "The `retry_` policy is undecided. Preserve the current `retry_` policy.",
        "The `retry` policy is undecided. Preserve the current `retry` policy.",
        "However, retry policy is undecided. Preserve the current retry policy.",
    ] {
        let task = filed(&workspace, description);
        assert_no_consequential_hold(&assess(&workspace, &task, json!([])), description);
        assert_public_clear(&workspace, &task);
    }
}

fn non_ascii_policy_names_keep_their_internal_underscore() {
    let workspace = Workspace::new();

    // An underscore beside an accented letter is part of the name, so the name
    // without it is a different policy. The last spelling is decomposed.
    for (open, other) in [
        ("caf\u{e9}_retry", "caf\u{e9}retry"),
        ("retry_\u{e9}tat", "retry\u{e9}tat"),
        ("cafe\u{301}_retry", "cafe\u{301}retry"),
    ] {
        let description =
            format!("The {open} policy is undecided. Preserve the current {other} policy.");
        let task = filed(&workspace, &description);
        assert_holds(
            &assess(&workspace, &task, json!([])),
            "the policy choice",
            &description,
        );
        assert_public_hold(&workspace, &task, "the policy choice");
    }

    for description in [
        "The caf\u{e9}_retry policy is undecided. Preserve the current caf\u{e9}_retry policy.",
        "The _caf\u{e9}_ policy is undecided. Preserve the current caf\u{e9} policy.",
        // The identifier is one word, so its last part is no policy noun.
        "The name of the caf\u{e9}_policy helper is undecided.",
    ] {
        let task = filed(&workspace, description);
        assert_no_consequential_hold(&assess(&workspace, &task, json!([])), description);
        assert_public_clear(&workspace, &task);
    }
}

fn filed(workspace: &Workspace, description: &str) -> Task {
    task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Consequential decision fixture".into(),
            description: description.into(),
            acceptance_criteria: vec!["The fixture repair is observable.".into()],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Proposed),
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap()
}

fn assess(workspace: &Workspace, task: &Task, utility_warnings: Value) -> Value {
    let prepared = workspace.prepare(&[&task.id]);
    let current = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assert_eq!(current.status, TaskStatus::Proposed);
    let assessment = json!({
        "task_id": task.id,
        "context_files_before": current.context_files,
        "context_files_after": ["file:README.md"],
        "disposition": "selectors",
        "recommended_crew": "fixture",
        "recommended_complexity": "low",
        "confidence": "high",
        "assessment_rationale": "README.md contains the affected material.",
        "validation_approach": "Exercise the task-pilot hold boundary.",
        "evidence_gaps": [],
        "reassessment_triggers": [],
        "blocked_by": [],
        "adr_conflicts": [],
        "utility_warnings": utility_warnings,
        "surface_warnings": [],
        "duplicate_of": null,
        "already_landed": null,
    });
    let applied = workspace.action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": workspace.repo,
            "prepared": prepared,
            "results": [{
                "partition_index": 0,
                "task_ids": [task.id],
                "tasks": [assessment],
            }],
        }),
    );
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Proposed,
        "apply records the hold and leaves the task proposed"
    );
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap())
}

fn assert_holds(audit: &Value, decision: &str, message: &str) {
    let warnings = audit["assessment"]["utility_warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("{message}: {audit}"));
    let finding = warnings
        .iter()
        .find(|finding| {
            finding["text"]
                .as_str()
                .is_some_and(|text| text.to_ascii_lowercase().contains(decision))
        })
        .unwrap_or_else(|| panic!("{message}: no finding names {decision}: {audit}"));
    assert_eq!(finding["holds_promotion"], true, "{message}: {finding}");
    assert_eq!(
        finding["hold"], "undecided_consequential_decision",
        "{message}: {finding}"
    );
}

fn assert_no_consequential_hold(audit: &Value, message: &str) {
    let warnings = audit["assessment"]["utility_warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        warnings.iter().all(|finding| {
            finding.get("hold").and_then(Value::as_str) != Some("undecided_consequential_decision")
                && finding.get("holds_promotion").and_then(Value::as_bool) != Some(true)
        }),
        "{message}: {warnings:?}"
    );
}

fn assert_public_hold(workspace: &Workspace, task: &Task, decision: &str) {
    let findings = public_warnings(workspace, task);
    assert!(
        findings.iter().any(|finding| {
            finding.kind == "utility_warnings"
                && finding.text.to_ascii_lowercase().contains(decision)
        }),
        "task_pilot_warnings must name {decision} for a proposed task: {findings:?}"
    );
}

fn assert_public_clear(workspace: &Workspace, task: &Task) {
    let findings = public_warnings(workspace, task);
    assert!(
        findings.is_empty(),
        "task_pilot_warnings must be empty when no consequential decision is open: {findings:?}"
    );
}

fn public_warnings(
    workspace: &Workspace,
    task: &Task,
) -> Vec<orbit_types::workflow::DrainHoldFinding> {
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    orbit_core::app::task::task_pilot_warning_findings(
        workspace.runtime.stored(),
        task,
        &comments,
        &|_| false,
    )
}

// Each case builds a real workspace, so the rows share one isolated child.
crate::scenario_table!(
    consequential_decision_scenarios,
    undecided_consequential_decision_holds_and_ordinary_choice_does_not,
    unrelated_resolution_cue_does_not_clear_surface_hold,
    wrapped_stop_and_report_convention_does_not_hold,
    omitted_subject_stops_at_table_cell_separator,
    unprefixed_markdown_table_rows_do_not_share_resolution_cues,
    non_ascii_policy_names_keep_their_internal_underscore,
    ambiguous_open_markers_hold_ownership,
    predicative_and_plural_open_policy_phrasing_holds,
    open_ownership_and_policy_choices_hold_when_a_verb_follows,
    snake_case_identifiers_are_one_word,
    underscore_emphasis_keeps_the_hold_and_snake_case_stays_one_word,
    inline_code_edge_underscores_are_literal,
    markdown_boundaries_and_literal_underscores_preserve_policy_holds,
);
