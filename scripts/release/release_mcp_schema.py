"""Compare MCP tool snapshots independently of release and Git handling."""

import json
import re
from dataclasses import dataclass
from decimal import Decimal


class McpSnapshotError(ValueError):
    """A snapshot is not a readable MCP tool catalog."""


def compare_mcp_catalogs(old, new):
    """Return ordered descriptions of non-additive changes between decoded catalogs."""
    found = []
    for name in sorted(old):
        if name not in new:
            found.append(f"tool `{name}` removed")
            continue
        before, after = old[name], new[name]
        path_map, unmatched, removed, paired = alternative_path_map(before, after)
        compare_alternatives(name, before, after, unmatched, removed, paired, found.append)
        alignment = align_tool_facts(before, after, path_map, unmatched, paired)
        compare_locations(name, alignment, found.append)
        compare_conditionals(name, alignment, found.append)
        compare_required_properties(name, alignment, found.append)
    return found


def compare_alternatives(name, before, after, unmatched, removed, paired, report):
    """Report removed or overlapping alternatives from the shared pairing."""
    paired_to_baseline = dict(paired)
    for baseline, keyword in removed:
        report(f"`{name}` `{baseline}` {keyword} alternative removed")
    for current in sorted(unmatched, key=lambda path: (path.count("{"), path)):
        if under_unmatched_alternative(
                current, {path for path in unmatched if path != current}):
            continue
        for (parent, keyword), new_branches in after.get("alternatives", {}).items():
            prefix = f"{parent}{{{keyword}"
            if not current.startswith(prefix) or keyword != "oneOf":
                continue
            try:
                new_index = int(current[len(prefix):-1])
                branch = new_branches[new_index]
            except (ValueError, IndexError):
                continue
            paired_baseline_pair = paired_to_baseline.get((parent, keyword))
            if not paired_baseline_pair:
                continue
            old_branches = before.get("alternatives", {}).get(paired_baseline_pair, [])
            if not old_branches:
                continue
            if any(not schemas_disjoint(branch, old) for old in old_branches):
                report(f"`{name}` `{current}` oneOf alternative "
                       f"overlaps an existing alternative")
            break


@dataclass
class ToolAlignment:
    """Normalized per-tool facts shared by the comparison stages."""
    after: object
    after_boolean: object
    after_closed: object
    after_closed_loc: object
    after_conditionals_loc: object
    after_consts: object
    after_consts_loc: object
    after_enums: object
    after_enums_loc: object
    after_false_locs: object
    after_locs: object
    after_pn_loc: object
    after_prop_kw_loc: object
    after_properties: object
    after_properties_keywords: object
    after_property_names: object
    after_props_loc: object
    after_required: object
    after_types: object
    after_types_loc: object
    before: object
    before_closed_loc: object
    before_conditionals_loc: object
    before_consts_loc: object
    before_enums_loc: object
    before_false_locs: object
    before_false_raws: object
    before_locs: object
    before_pn_loc: object
    before_prop_kw_loc: object
    before_props_loc: object
    before_required: object
    before_types_loc: object
    display_path_for: object
    paired_baseline: object
    paired_current: object
    path_map: object
    required_by_enclosing_location: object
    same_instance_location: object
    selector_required: object
    unconditionally_required_in_conditionals: object
    unguarded_false_locs: object
    unmatched: object


def align_tool_facts(before, after, path_map, unmatched, paired):
    """Translate and group facts once using the alternative pairing."""
    paired_current = {current for current, _ in paired}
    paired_baseline = {baseline for _, baseline in paired}
    after_properties = translated_facts(after.get("properties", {}), path_map, unmatched)
    after_types = translated_facts(after.get("type", {}), path_map, unmatched)
    after_enums = translated_facts(after.get("enum", {}), path_map, unmatched)
    after_consts = translated_facts(after.get("const", {}), path_map, unmatched)
    after_nodes = translated_facts(
        {path: True for path in after.get("schema_nodes", set())}, path_map, unmatched)
    after_closed = translated_facts(
        {path: True for path in after.get("closed_objects", set())}, path_map, unmatched)
    after_boolean = translated_facts(after.get("boolean", {}), path_map, unmatched)
    after_properties_keywords = translated_facts(
        after.get("properties_keywords", {}), path_map, unmatched)
    after_property_names = translated_facts(
        after.get("property_names", {}), path_map, unmatched)

    def group_by_loc(mapping):
        grouped = {}
        for raw, value in mapping.items():
            grouped.setdefault(location(raw), []).append((raw, value))
        return grouped

    def display_path_for(loc, *mappings):
        for mapping in mappings:
            matches = [raw for raw in mapping if location(raw) == loc]
            if len(matches) == 1:
                return matches[0]
        return loc

    before_locs = {location(p) for p in before.get("schema_nodes", set())}
    after_locs = {location(p) for p in after_nodes}
    before_false_raws = {
        p for p, value in before.get("boolean", {}).items()
        if value is False and not p.endswith("[additionalProperties]")
    }
    before_false_locs = {location(p) for p in before_false_raws}

    def guarded_arm(raw):
        """Whether `raw` is a then/else arm that only some instances meet.

        An arm rejects just the instances its own `if` selects it for, so
        a sibling arm that merges into the same instance location keeps
        judging the rest. An always-true `if` (for `then`) or an `if` of
        false (for `else`) selects every instance, so that arm is not
        guarded.
        """
        for arm, selects_all in (("[then]", is_always_true), ("[else]", lambda c: c is False)):
            if raw.endswith(arm):
                cond = before.get("conditionals", {}).get(raw[:-len(arm)])
                return cond is not None and not selects_all(cond.get("if"))
        return False

    unguarded_false_locs = {
        location(p) for p in before_false_raws if not guarded_arm(p)}
    after_false_locs = {
        location(p) for p, value in after_boolean.items()
        if value is False and not p.endswith("[additionalProperties]")
    }

    before_types_loc = group_by_loc(before.get("type", {}))
    after_types_loc = group_by_loc(after_types)
    before_enums_loc = group_by_loc(before.get("enum", {}))
    after_enums_loc = group_by_loc(after_enums)
    before_consts_loc = group_by_loc(before.get("const", {}))
    after_consts_loc = group_by_loc(after_consts)
    before_closed_loc = group_by_loc({p: True for p in before.get("closed_objects", set())})
    after_closed_loc = group_by_loc(after_closed)
    before_props_loc = group_by_loc(before.get("properties", {}))
    after_props_loc = group_by_loc(after_properties)
    before_prop_kw_loc = group_by_loc(before.get("properties_keywords", {}))
    after_prop_kw_loc = group_by_loc(after_properties_keywords)
    before_pn_loc = group_by_loc(before.get("property_names", {}))
    after_pn_loc = group_by_loc(after_property_names)

    def same_instance_location(left, right):
        left = location(left)
        right = location(right)
        if left == right:
            return True
        if not right.startswith(left):
            return False
        suffix = right[len(left):]
        return re.fullmatch(r"(?:\{(?:anyOf|oneOf)\d+\})+", suffix) is not None

    def required_by_location(facts):
        grouped = {}
        for raw, req in facts.get("required", {}).items():
            grouped.setdefault(location(raw), set()).update(req)
        return grouped

    before_required = required_by_location(before)

    def unconditionally_required_in_conditionals(loc):
        names = set()
        for raw_path, cond in before.get("conditionals", {}).items():
            if location(raw_path) != loc:
                continue
            cond_if = cond.get("if")
            then_req = effective_top_required(cond.get("then"))
            else_req = effective_top_required(cond.get("else"))
            if is_always_true(cond_if):
                names.update(then_req)
            elif cond_if is False:
                names.update(else_req)
            else:
                names.update(then_req & else_req)
        return names

    def selector_required(schema):
        """The `if` as a required-names set, or None when it has any other shape."""
        if (isinstance(schema, dict) and set(schema) == {"required"}
                and isinstance(schema["required"], list)):
            return set(schema["required"])
        return None

    before_conditionals_loc = group_by_loc(before.get("conditionals", {}))
    after_conditionals_raw = translated_facts(
        after.get("conditionals", {}), path_map, unmatched)
    after_conditionals_loc = group_by_loc(after_conditionals_raw)

    def required_by_enclosing_location(loc, prop):
        """Whether `prop` was already required wherever `loc` applies.

        A then/else/anyOf/oneOf branch constrains the same instance as
        its enclosing schema, so a property the enclosing schema already
        required of every instance is not a new demand when the
        requirement moves into the branch. Likewise, a property already
        required by every reachable branch of a conditional at `loc` is
        not newly required when moved to `loc`, and a property required by
        an active `if` selector is already present in `then`.
        """
        if prop in unconditionally_required_in_conditionals(loc):
            return True
        # Each `then` arm is guarded by its own `if` only: a sibling
        # conditional that selects `prop` says nothing about requests this
        # arm judges. Every arm that newly demands `prop` must carry it.
        demanding = [raw for raw, names in after_required_raw.items()
                     if location(raw) == loc and prop in names]
        if demanding and all(
                raw.endswith("[then]")
                and prop in (selector_required(
                    after_conditionals_raw.get(raw[:-len("[then]")], {}).get("if"))
                    or set())
                for raw in demanding):
            return True
        for outer, names in before_required.items():
            if prop not in names or not loc.startswith(outer) or loc == outer:
                continue
            suffix = loc[len(outer):]
            if re.fullmatch(r"(?:\[(?:then|else)\]|\{(?:anyOf|oneOf)\d+\})+", suffix):
                return True
        return False
    translated_after = dict(after)
    translated_after["required"] = translated_facts(after.get("required", {}), path_map, unmatched)
    after_required_raw = translated_after["required"]
    after_required = required_by_location(translated_after)
    return ToolAlignment(
        after=after,
        after_boolean=after_boolean,
        after_closed=after_closed,
        after_closed_loc=after_closed_loc,
        after_conditionals_loc=after_conditionals_loc,
        after_consts=after_consts,
        after_consts_loc=after_consts_loc,
        after_enums=after_enums,
        after_enums_loc=after_enums_loc,
        after_false_locs=after_false_locs,
        after_locs=after_locs,
        after_pn_loc=after_pn_loc,
        after_prop_kw_loc=after_prop_kw_loc,
        after_properties=after_properties,
        after_properties_keywords=after_properties_keywords,
        after_property_names=after_property_names,
        after_props_loc=after_props_loc,
        after_required=after_required,
        after_types=after_types,
        after_types_loc=after_types_loc,
        before=before,
        before_closed_loc=before_closed_loc,
        before_conditionals_loc=before_conditionals_loc,
        before_consts_loc=before_consts_loc,
        before_enums_loc=before_enums_loc,
        before_false_locs=before_false_locs,
        before_false_raws=before_false_raws,
        before_locs=before_locs,
        before_pn_loc=before_pn_loc,
        before_prop_kw_loc=before_prop_kw_loc,
        before_props_loc=before_props_loc,
        before_required=before_required,
        before_types_loc=before_types_loc,
        display_path_for=display_path_for,
        paired_baseline=paired_baseline,
        paired_current=paired_current,
        path_map=path_map,
        required_by_enclosing_location=required_by_enclosing_location,
        same_instance_location=same_instance_location,
        selector_required=selector_required,
        unconditionally_required_in_conditionals=unconditionally_required_in_conditionals,
        unguarded_false_locs=unguarded_false_locs,
        unmatched=unmatched,
    )


def compare_locations(name, alignment, report):
    """Report location differences."""
    after = alignment.after
    after_boolean = alignment.after_boolean
    after_closed = alignment.after_closed
    after_closed_loc = alignment.after_closed_loc
    after_consts = alignment.after_consts
    after_consts_loc = alignment.after_consts_loc
    after_enums = alignment.after_enums
    after_enums_loc = alignment.after_enums_loc
    after_false_locs = alignment.after_false_locs
    after_locs = alignment.after_locs
    after_pn_loc = alignment.after_pn_loc
    after_prop_kw_loc = alignment.after_prop_kw_loc
    after_properties = alignment.after_properties
    after_properties_keywords = alignment.after_properties_keywords
    after_property_names = alignment.after_property_names
    after_props_loc = alignment.after_props_loc
    after_types = alignment.after_types
    after_types_loc = alignment.after_types_loc
    before = alignment.before
    before_closed_loc = alignment.before_closed_loc
    before_consts_loc = alignment.before_consts_loc
    before_enums_loc = alignment.before_enums_loc
    before_false_locs = alignment.before_false_locs
    before_false_raws = alignment.before_false_raws
    before_locs = alignment.before_locs
    before_pn_loc = alignment.before_pn_loc
    before_prop_kw_loc = alignment.before_prop_kw_loc
    before_props_loc = alignment.before_props_loc
    before_types_loc = alignment.before_types_loc
    display_path_for = alignment.display_path_for
    paired_baseline = alignment.paired_baseline
    paired_current = alignment.paired_current
    path_map = alignment.path_map
    unguarded_false_locs = alignment.unguarded_false_locs
    unmatched = alignment.unmatched
    for loc in sorted(before_locs | before_false_locs):
        if loc in before_false_locs:
            if (inside_oneof(loc)
                    and (loc in after_locs or loc in after_false_locs)
                    and loc not in after_false_locs):
                dpath = display_path_for(loc, before.get("boolean", {}))
                report(f"`{name}` `{dpath}` boolean schema relaxed "
                       "inside oneOf alternative")
            # A sibling arm that shares the location with a guarded false
            # arm still has its own contract to compare.
            if loc in unguarded_false_locs or loc not in before_locs:
                continue
        if loc not in after_locs and loc not in after_false_locs:
            if inside_oneof(loc):
                if loc in before_pn_loc and any(
                        constrains_instances(pn) for _, pn in before_pn_loc[loc]):
                    dpath = display_path_for(loc, before.get("property_names", {}))
                    report(f"`{name}` `{dpath}[propertyNames]` propertyNames "
                           "constraint removed inside oneOf alternative")
            continue
        if loc in after_false_locs and (
                loc not in before_false_locs
                or any(location(raw) == loc and raw not in before_false_raws
                       for raw, value in after_boolean.items() if value is False)):
            dpath = display_path_for(loc, before.get("schema_nodes", {}), after_boolean)
            report(f"`{name}` `{dpath}` schema tightened to false")
            continue

        # type
        old_t_entries = before_types_loc.get(loc, [])
        new_t_entries = after_types_loc.get(loc, [])
        old_types = None
        for _, tjson in old_t_entries:
            tset = expand_type_names(tjson)
            old_types = tset if old_types is None else (old_types & tset)
        new_types = None
        for _, tjson in new_t_entries:
            tset = expand_type_names(tjson)
            new_types = tset if new_types is None else (new_types & tset)
        if old_types is None and new_types is not None:
            dpath = display_path_for(loc, after_types, before.get("schema_nodes", {}))
            report(f"`{name}` `{dpath}` type constraint added")
        elif old_types is not None and new_types is None:
            if inside_oneof(loc) or loc.startswith("outputSchema"):
                dpath = display_path_for(loc, before.get("type", {}))
                suffix = " inside oneOf alternative" if inside_oneof(loc) else ""
                report(f"`{name}` `{dpath}` type constraint removed{suffix}")
        elif old_types is not None and new_types is not None:
            # Output consumers may still validate against the old schema;
            # newly permitted output types can therefore break them too.
            if not (old_types <= new_types) or (
                    loc.startswith("outputSchema") and not (new_types <= old_types)):
                dpath = display_path_for(loc, before.get("type", {}), after_types)
                if len(old_t_entries) == 1 and len(new_t_entries) == 1:
                    report(f"`{name}` `{dpath}` type {old_t_entries[0][1]} → {new_t_entries[0][1]}")
                else:
                    change = "changed" if loc.startswith("outputSchema") else "narrowed"
                    report(f"`{name}` `{dpath}` type constraint {change}")
            elif new_types > old_types and inside_oneof(loc):
                dpath = display_path_for(loc, before.get("type", {}))
                report(f"`{name}` `{dpath}` type constraint relaxed "
                       "inside oneOf alternative")

        # enum and const
        old_e_entries = before_enums_loc.get(loc, [])
        new_e_entries = after_enums_loc.get(loc, [])
        old_c_entries = before_consts_loc.get(loc, [])
        new_c_entries = after_consts_loc.get(loc, [])
        old_allowed = None
        for _, eset in old_e_entries:
            old_allowed = eset if old_allowed is None else (old_allowed & eset)
        for _, cval in old_c_entries:
            old_allowed = {cval} if old_allowed is None else (old_allowed & {cval})
        new_allowed = None
        for _, eset in new_e_entries:
            new_allowed = eset if new_allowed is None else (new_allowed & eset)
        for _, cval in new_c_entries:
            new_allowed = {cval} if new_allowed is None else (new_allowed & {cval})
        if old_allowed is None and new_allowed is not None:
            kw = "const" if new_c_entries and not new_e_entries else "enum"
            dpath = display_path_for(loc, after_consts if kw == "const" else after_enums,
                                     before.get("schema_nodes", {}))
            report(f"`{name}` `{dpath}` {kw} constraint added")
        elif old_allowed is not None and new_allowed is None:
            if inside_oneof(loc):
                kw = "const" if old_c_entries and not old_e_entries else "enum"
                dpath = display_path_for(loc, before.get("const" if kw == "const" else "enum", {}))
                report(f"`{name}` `{dpath}` {kw} constraint removed "
                       "inside oneOf alternative")
        elif old_allowed is not None and new_allowed is not None:
            dropped = old_allowed - new_allowed
            if dropped:
                if old_c_entries and (new_c_entries or not old_e_entries):
                    dpath = display_path_for(loc, before.get("const", {}), after_consts)
                    report(f"`{name}` `{dpath}` const constraint changed")
                else:
                    dpath = display_path_for(loc, before.get("enum", {}), after_enums)
                    for value in sorted(dropped, key=repr):
                        report(f"`{name}` `{dpath}` enum value {_json_key_display(value)} removed")
            if inside_oneof(loc) and new_allowed > old_allowed:
                dpath = display_path_for(loc, before.get("enum", {}), before.get("const", {}))
                for value in sorted(new_allowed - old_allowed, key=repr):
                    report(f"`{name}` `{dpath}` enum value {_json_key_display(value)} added "
                           "inside oneOf alternative")

        # additionalProperties: false (closed_objects)
        old_closed = before_closed_loc.get(loc, [])
        new_closed = after_closed_loc.get(loc, [])
        if not old_closed and new_closed:
            dpath = display_path_for(loc, after_closed, before.get("schema_nodes", {}))
            report(f"`{name}` `{dpath}` additionalProperties closed")
        elif old_closed and not new_closed and inside_oneof(loc):
            dpath = display_path_for(loc, {p: True for p in before.get("closed_objects", set())})
            report(f"`{name}` `{dpath}` additionalProperties relaxed "
                   "inside oneOf alternative")
        elif old_closed and new_closed:
            old_allowed_props = set.intersection(
                *(before.get("properties", {}).get(raw, set()) for raw, _ in old_closed))
            new_allowed_props = set.intersection(
                *(after_properties.get(raw, set()) for raw, _ in new_closed))
            if old_allowed_props - new_allowed_props:
                dpath = display_path_for(loc, after_closed, before.get("schema_nodes", {}))
                report(f"`{name}` `{dpath}` properties removed from closed object")

        # properties & properties_keywords
        old_kw_entries = before_prop_kw_loc.get(loc, [])
        new_kw_entries = after_prop_kw_loc.get(loc, [])
        old_prop_names = set().union(*(names for _, names in before_props_loc.get(loc, [])))
        new_prop_names = set().union(*(names for _, names in after_props_loc.get(loc, [])))
        if not old_kw_entries and any(
                constrains_instances(child)
                for _, props in new_kw_entries for child in props.values()):
            dpath = display_path_for(loc, after_properties_keywords, before.get("schema_nodes", {}))
            report(f"`{name}` `{dpath}` properties constraint added")
        if old_kw_entries and not new_kw_entries:
            if old_prop_names and inside_oneof(loc):
                dpath = display_path_for(loc, before.get("properties", {}))
                report(f"`{name}` `{dpath}` properties constraint removed "
                       "inside oneOf alternative")
            if old_prop_names and new_closed:
                dpath = display_path_for(loc, before.get("properties", {}))
                report(f"`{name}` `{dpath}` properties removed from closed object")
        elif old_kw_entries and new_kw_entries:
            for prop in sorted(old_prop_names - new_prop_names):
                raw_owner = next(
                    (raw for raw, names in before_props_loc.get(loc, []) if prop in names),
                    loc)
                report(f"`{name}` property `{raw_owner}.{prop}` removed or renamed")

        # propertyNames
        old_pn_entries = before_pn_loc.get(loc, [])
        new_pn_entries = after_pn_loc.get(loc, [])
        if not old_pn_entries and any(constrains_instances(pn) for _, pn in new_pn_entries):
            dpath = display_path_for(loc, after_property_names, before.get("schema_nodes", {}))
            report(f"`{name}` `{dpath}[propertyNames]` propertyNames constraint added")
        elif (any(constrains_instances(pn) for _, pn in old_pn_entries)
              and not new_pn_entries and inside_oneof(loc)):
            dpath = display_path_for(loc, before.get("property_names", {}))
            report(f"`{name}` `{dpath}[propertyNames]` propertyNames constraint removed "
                   "inside oneOf alternative")

        # Newly added anyOf/oneOf applicator at an existing non-false location.
        # Applicators pair by identity, not location: an independent sibling of
        # the same keyword is a new conjunct even where one already constrained
        # `loc`. Only when a baseline applicator at `loc` lost its counterpart
        # is the addition a replacement (anyOf <-> oneOf), which the removals
        # from alternative_path_map already report.
        replaced_here = any(
            location(bp) == loc and (bp, bkw) not in paired_baseline
            for bp, bkw in before.get("alternatives", {}))
        if not replaced_here:
            for kw in ("anyOf", "oneOf"):
                for ap, akw in after.get("alternatives", {}):
                    if (akw != kw or (ap, akw) in paired_current
                            or under_unmatched_alternative(ap, unmatched)):
                        continue
                    remapped_ap = remap_alternative_path(ap, path_map)
                    if location(remapped_ap) != loc:
                        continue
                    branches = after["alternatives"][(ap, akw)]
                    if kw == "anyOf":
                        if not branches or all(constrains_instances(b) for b in branches):
                            report(f"`{name}` `{loc}` anyOf constraint added")
                    elif not (len(branches) == 1 and not constrains_instances(branches[0])):
                        report(f"`{name}` `{loc}` oneOf constraint added")


def compare_conditionals(name, alignment, report):
    """Report conditional differences."""
    after_conditionals_loc = alignment.after_conditionals_loc
    after_locs = alignment.after_locs
    before_conditionals_loc = alignment.before_conditionals_loc
    before_locs = alignment.before_locs
    before_required = alignment.before_required
    selector_required = alignment.selector_required
    unconditionally_required_in_conditionals = alignment.unconditionally_required_in_conditionals
    unguarded_false_locs = alignment.unguarded_false_locs
    def conditional_edit_demands(path, old_cond, new_cond):
        """Branches that newly judge instances an edited `if` moves to them.

        An instance valid before met its old branch. After the edit it
        meets the branch its new selector picks, so the move rejects it
        when the destination demands more than the source did: a
        required name neither the source nor the enclosing schema
        required, or non-required constraints the source did not carry.
        A nested `required` set that is a subset of the source arm's set
        at the same position is not a new demand.
        """
        old_if = old_cond.get("if")
        new_if = new_cond.get("if")
        old_true = is_always_true(old_if)
        new_true = is_always_true(new_if)
        if old_true and new_true:
            return []
        if old_if is False and new_if is False:
            return []
        if old_true:
            moves = [("then", "else")]
        elif old_if is False:
            moves = [("else", "then")]
        elif new_true:
            moves = [("else", "then")]
        elif new_if is False:
            moves = [("then", "else")]
        else:
            old_names = selector_required(old_if)
            new_names = selector_required(new_if)
            if old_names is not None and new_names is not None:
                if new_names == old_names:
                    return []
                if new_names > old_names:
                    moves = [("then", "else")]
                elif new_names < old_names:
                    moves = [("else", "then")]
                else:
                    moves = [("then", "else"), ("else", "then")]
            else:
                moves = [("then", "else"), ("else", "then")]
        enclosing = before_required.get(location(path), set())
        demands = []
        for source_key, target_key in moves:
            source = old_cond.get(source_key, True)
            target = new_cond.get(target_key, True)
            if target is True or target == {}:
                continue
            guaranteed = set(enclosing)
            if target_key == "then":
                new_if_req = selector_required(new_if)
                if new_if_req is not None:
                    guaranteed.update(new_if_req)
            extra = sorted(effective_top_required(target) - effective_top_required(source) - guaranteed)
            target_rest = schema_without_top_required(target)
            source_rest = schema_without_top_required(source)
            stricter = (constrains_instances(target_rest)
                        and not nested_required_subset_only(target_rest, source_rest))
            if extra or stricter or target is False:
                demands.append((target_key, extra))
        return demands
    for loc in sorted(set(before_conditionals_loc) | set(after_conditionals_loc)):
        if loc in unguarded_false_locs:
            continue
        old_list = list(before_conditionals_loc.get(loc, []))
        new_list = list(after_conditionals_loc.get(loc, []))
        paired = []
        used_old = set()
        used_new = set()
        for new_idx, (new_raw, new_cond) in enumerate(new_list):
            for old_idx, (old_raw, old_cond) in enumerate(old_list):
                if old_idx not in used_old and new_raw == old_raw:
                    paired.append((old_raw, old_cond, new_raw, new_cond))
                    used_old.add(old_idx)
                    used_new.add(new_idx)
                    break
        rem_old = [i for i in range(len(old_list)) if i not in used_old]
        rem_new = [i for i in range(len(new_list)) if i not in used_new]
        if len(rem_old) == 1 and len(rem_new) == 1:
            old_raw, old_cond = old_list[rem_old[0]]
            new_raw, new_cond = new_list[rem_new[0]]
            paired.append((old_raw, old_cond, new_raw, new_cond))
            used_old.add(rem_old[0])
            used_new.add(rem_new[0])

        enclosing = before_required.get(loc, set()) | unconditionally_required_in_conditionals(loc)

        def nested_required_on_enclosing(prop_path, at=loc):
            path = at + "".join(f".{part}" for part in prop_path)
            return before_required.get(path, set())

        for old_raw, old_cond, new_raw, new_cond in paired:
            if _json_value_key(old_cond["if"]) != _json_value_key(new_cond["if"]):
                for target_key, extra in conditional_edit_demands(old_raw, old_cond, new_cond):
                    needs = (" and now requires " + ", ".join(f"`{item}`" for item in extra)
                             if extra else "")
                    report(f"`{name}` `{old_raw}` conditional `if` edited: instances it moves "
                           f"into `{target_key}` meet a stricter branch{needs}")
                if inside_oneof(loc) and loc in after_locs:
                    # A selector only decides which arm judges an instance, so
                    # editing it matters only when some arm constrains instances.
                    if (not (is_always_true(old_cond["if"]) and is_always_true(new_cond["if"]))
                            and (constrains_instances(old_cond) or constrains_instances(new_cond))):
                        report(f"`{name}` `{old_raw}` conditional `if` edited "
                               "inside oneOf alternative")
            new_if = new_cond["if"]
            if "then" not in old_cond and "then" in new_cond and new_if is not False:
                already = enclosing | (selector_required(new_if) or set())
                if constrains_beyond_required(
                        new_cond["then"], already, nested_required_on_enclosing):
                    report(f"`{name}` `{old_raw}` conditional `then` branch added")
            if "else" not in old_cond and "else" in new_cond and not is_always_true(new_if):
                if constrains_beyond_required(
                        new_cond["else"], enclosing, nested_required_on_enclosing):
                    report(f"`{name}` `{old_raw}` conditional `else` branch added")
            if inside_oneof(loc) and loc in after_locs:
                old_if = old_cond["if"]
                if ("then" in old_cond and "then" not in new_cond
                        and old_if is not False and constrains_instances(old_cond["then"])):
                    report(f"`{name}` `{old_raw}` conditional `then` removed "
                           "inside oneOf alternative")
                if ("else" in old_cond and "else" not in new_cond
                        and not is_always_true(old_if) and constrains_instances(old_cond["else"])):
                    report(f"`{name}` `{old_raw}` conditional `else` removed "
                           "inside oneOf alternative")

        if loc in before_locs and loc in after_locs:
            for new_idx, (new_raw, new_cond) in enumerate(new_list):
                if new_idx in used_new:
                    continue
                new_if = new_cond["if"]
                then_adds = (
                    "then" in new_cond and new_if is not False
                    and constrains_beyond_required(
                        new_cond["then"], enclosing | (selector_required(new_if) or set()),
                        nested_required_on_enclosing))
                else_adds = (
                    "else" in new_cond and not is_always_true(new_if)
                    and constrains_beyond_required(
                        new_cond["else"], enclosing, nested_required_on_enclosing))
                if then_adds or else_adds:
                    report(f"`{name}` `{loc}` conditional constraint added")

        if inside_oneof(loc) and loc in after_locs:
            for old_idx, (old_raw, old_cond) in enumerate(old_list):
                if old_idx in used_old:
                    continue
                old_if = old_cond["if"]
                then_had = ("then" in old_cond and old_if is not False
                            and constrains_instances(old_cond["then"]))
                else_had = ("else" in old_cond and not is_always_true(old_if)
                            and constrains_instances(old_cond["else"]))
                if then_had or else_had:
                    report(f"`{name}` `{old_raw}` conditional constraint removed "
                           "inside oneOf alternative")


def compare_required_properties(name, alignment, report):
    """Report required properties differences."""
    after_locs = alignment.after_locs
    after_properties = alignment.after_properties
    after_required = alignment.after_required
    before = alignment.before
    before_locs = alignment.before_locs
    before_required = alignment.before_required
    required_by_enclosing_location = alignment.required_by_enclosing_location
    same_instance_location = alignment.same_instance_location
    unguarded_false_locs = alignment.unguarded_false_locs
    removed_properties = []
    for path, names in before.get("properties", {}).items():
        if path in after_properties:
            removed_properties.append((path, names - after_properties[path]))
    for loc, required in sorted(after_required.items()):
        if loc in unguarded_false_locs or loc not in before_locs or loc not in after_locs:
            continue
        for prop in sorted(required - before_required.get(loc, set())):
            if required_by_enclosing_location(loc, prop):
                continue
            report(f"`{name}` property `{loc}.{prop}` newly required")
    # Dropping a requirement normally only admits more input. In a oneOf
    # branch it can create a second match and reject a formerly valid one.
    for loc, required in sorted(before_required.items()):
        if (not inside_oneof(loc) or loc not in before_locs
                or loc not in after_locs):
            continue
        for prop in sorted(required - after_required.get(loc, set())):
            if any(prop in names and same_instance_location(path, loc)
                   for path, names in removed_properties):
                continue
            report(f"`{name}` property `{loc}.{prop}` no longer required "
                   "inside oneOf alternative")


def inside_oneof(path):
    return re.search(r"\{oneOf\d+\}", path) is not None

def location(raw):
    return re.sub(r"\{allOf(?:_new_)?\d+\}", "", raw)

def effective_top_required(schema):
    if not isinstance(schema, dict):
        return set()
    names = set(schema["required"]) if isinstance(schema.get("required"), list) else set()
    for child in schema.get("allOf") or []:
        names.update(effective_top_required(child))
    return names

def constrains_instances(schema):
    if isinstance(schema, bool):
        return not schema
    if not isinstance(schema, dict):
        return True
    annotations = {"title", "description", "default", "examples", "deprecated",
                   "readOnly", "writeOnly", "$comment", "$schema", "$id"}
    has_if = isinstance(schema.get("if"), (dict, bool))
    for key, value in schema.items():
        if key in annotations:
            continue
        if key == "properties" and isinstance(value, dict):
            if any(constrains_instances(child) for child in value.values()):
                return True
        elif key == "required" and value == []:
            continue
        elif key in ("items", "additionalProperties", "propertyNames") and not constrains_instances(value):
            continue
        elif key == "allOf" and isinstance(value, list):
            if any(constrains_instances(child) for child in value):
                return True
        elif key in ("if", "then", "else"):
            if not has_if:
                continue
            if key == "if":
                continue
            cond_if = schema["if"]
            if key == "then" and cond_if is False:
                continue
            if key == "else" and is_always_true(cond_if):
                continue
            if constrains_instances(value):
                return True
        elif key == "anyOf" and isinstance(value, list):
            if value and not any(not constrains_instances(child) for child in value):
                return True
            if not value:
                return True
        elif key == "oneOf" and isinstance(value, list):
            if len(value) == 1:
                if constrains_instances(value[0]):
                    return True
            else:
                return True
        else:
            # Treat other validation and unknown keywords conservatively.
            return True
    return False

def constrains_beyond_required(schema, already_required, nested_guaranteed=None):
    """Whether `schema` rejects an instance the enclosing schema accepted.

    `already_required` is the top-level names already demanded. When
    `nested_guaranteed` is set, it maps a property-name tuple to names
    the enclosing schema already requires on that nested object; a
    nested `required` entry those names cover is not a new demand.
    """
    if schema is False:
        return True
    if not isinstance(schema, dict):
        return False
    if effective_top_required(schema) - already_required:
        return True
    stripped = schema_without_top_required(schema)
    if nested_guaranteed is not None:
        stripped = drop_guaranteed_nested_required(stripped, nested_guaranteed)
    return constrains_instances(stripped)

def expand_type_names(type_json):
    names = json.loads(type_json)
    items = set(names) if isinstance(names, list) else {names}
    if "number" in items:
        items.add("integer")
    return frozenset(items)


def is_always_true(schema):
    """Whether a JSON Schema accepts every JSON instance."""
    return (schema is True or schema == {}
            or (isinstance(schema, dict) and set(schema) == {"required"}
                and schema["required"] == []))


def schema_facts(schema, path, facts):
    """Flatten the structural facts of a JSON schema; descriptions are skipped."""
    if isinstance(schema, bool):
        # Record both booleans so tightening to `false` (rejects everything
        # previously accepted there) and relaxing `false` inside oneOf are
        # visible to the comparison. Only `true` is a schema node: it
        # accepts everything, so requiring a child there rejects previously
        # valid input, while `false` accepts nothing, so relaxing it to an
        # object outside oneOf only admits input.
        facts.setdefault("boolean", {})[path] = schema
        if schema:
            facts.setdefault("schema_nodes", set()).add(path)
        return
    if not isinstance(schema, dict):
        return
    facts.setdefault("schema_nodes", set()).add(path)
    if schema.get("additionalProperties") is False:
        facts.setdefault("closed_objects", set()).add(path)
    if "type" in schema:
        facts.setdefault("type", {})[path] = json.dumps(schema["type"], sort_keys=True)
    if "const" in schema:
        facts.setdefault("const", {})[path] = _json_value_key(schema["const"])
    if "enum" in schema:
        facts.setdefault("enum", {})[path] = {_json_value_key(v) for v in schema["enum"]}
    if "required" in schema and isinstance(schema["required"], list):
        facts.setdefault("required", {})[path] = set(schema["required"])
    properties = schema.get("properties")
    facts.setdefault("properties", {})[path] = set(properties) if isinstance(properties, dict) else set()
    if isinstance(properties, dict):
        facts.setdefault("properties_keywords", {})[path] = properties
        for name, child in properties.items():
            schema_facts(child, f"{path}.{name}", facts)
    # `then`/`else` carry the conditional contract (for example the
    # request_id-mode requirements of a tool) and `propertyNames` its key
    # enum; all three constrain instances like any inline schema. Per JSON
    # Schema, `then` and `else` apply only when `if` is present. `if` is a
    # selector, not a constraint: editing it moves instances between
    # branches, so it has no monotonic breaking direction. Record all arms
    # under `conditionals` so the comparison can judge `if` edits,
    # and flatten only reachable arms (`then` unless `if` is `false`,
    # `else` unless `if` is always true) so edits inside unreachable arms
    # never emit spurious signals.
    has_if = isinstance(schema.get("if"), (dict, bool))
    if has_if:
        facts.setdefault("conditionals", {})[path] = {
            key: schema[key] for key in ("if", "then", "else") if key in schema}
    if isinstance(schema.get("propertyNames"), (dict, bool)):
        facts.setdefault("property_names", {})[path] = schema["propertyNames"]
    subkeys = ["items", "additionalProperties", "propertyNames"]
    if has_if:
        cond_if = schema["if"]
        if cond_if is not False:
            subkeys.append("then")
        if not is_always_true(cond_if):
            subkeys.append("else")
    for key in subkeys:
        if isinstance(schema.get(key), (dict, bool)):
            schema_facts(schema[key], f"{path}[{key}]", facts)
    for key in ("anyOf", "oneOf", "allOf"):
        branches = schema.get(key) or []
        if key in schema and isinstance(branches, list):
            if key in ("anyOf", "oneOf"):
                facts.setdefault("alternatives", {})[(path, key)] = branches
            else:
                facts.setdefault("allof_branches", {})[path] = branches
        for index, child in enumerate(branches):
            schema_facts(child, f"{path}{{{key}{index}}}", facts)


def mcp_tools(text):
    """Decode a snapshot into `{tool name: schema facts}`.

    `None` is a snapshot absent from its revision and decodes to an empty
    catalog. Text that is not a tool array, or an object with a `tools` array,
    raises `McpSnapshotError` instead of decoding to an empty catalog.
    """
    if text is None:
        return {}
    try:
        data = json.loads(text)
    except ValueError as error:
        raise McpSnapshotError(f"not valid JSON: {error}") from error
    if isinstance(data, dict):
        if "tools" not in data:
            raise McpSnapshotError("JSON object has no `tools` member")
        tools = data["tools"]
    else:
        tools = data
    if not isinstance(tools, list):
        raise McpSnapshotError("tool catalog is not a JSON array")
    result = {}
    for index, tool in enumerate(tools):
        if not isinstance(tool, dict) or not isinstance(tool.get("name"), str):
            raise McpSnapshotError(f"tool entry {index} must be an object with a string name")
        facts = {}
        for key in ("inputSchema", "outputSchema"):
            if key in tool:
                schema_facts(tool[key], key, facts)
        result[tool["name"]] = facts
    return result


def schema_without_required(schema):
    """Return a branch's structure without its required-property constraints."""
    if isinstance(schema, list):
        return [schema_without_required(value) for value in schema]
    if isinstance(schema, dict):
        return {key: schema_without_required(value) for key, value in schema.items()
                if key != "required"}
    return schema


def schema_without_top_required(schema):
    """Drop `required` at the schema's own instance level, keeping nested ones.

    Only the schema's own `required` and that of its `allOf` children apply to
    the same instance; a `required` under `properties`, `items` and the like
    constrains a nested object and must keep counting as a constraint.
    """
    if not isinstance(schema, dict):
        return schema
    stripped = {key: value for key, value in schema.items() if key != "required"}
    if isinstance(stripped.get("allOf"), list):
        stripped["allOf"] = [schema_without_top_required(child) for child in stripped["allOf"]]
    return stripped


# Weakening `required` inside these keywords can reject an instance the
# stronger schema accepted: a `oneOf` branch can pick up a second match, a
# weaker schema under `not` rejects more, and a weaker `if` moves instances
# onto the other branch. `contains` joins them only beside `maxContains`: a
# weaker `contains` matches more items and can exceed that cap.
_NONMONOTONIC_REQUIRED_KEYWORDS = frozenset({"oneOf", "not", "if"})

# Literal JSON values, not subschemas. Their objects are compared by exact
# equality, so `{"required": ["b"]}` never stands in for `{"required": ["b", "d"]}`.
_LITERAL_VALUE_KEYWORDS = frozenset({"const", "enum", "default", "examples"})


def _string_list_set(value):
    if isinstance(value, list) and all(isinstance(item, str) for item in value):
        return set(value)
    return None


def nested_required_subset_only(target, source, under_nonmonotonic=False):
    """Whether `target` adds no constraint beyond a nested `required` subset.

    Equal schemas match. So does a schema whose `required` names are a subset
    of `source`'s at the same object, with every other keyword unchanged.
    That weakening cannot reject an instance `source` accepts under
    `properties`, `items`, `allOf` or `anyOf`. A difference inside `oneOf`,
    `not` or `if`, or inside `contains` beside `maxContains`, is not treated as
    redundant. Literal values (`const`, `enum`, `default`, `examples`) match
    only when exactly equal.
    """
    if _json_value_key(target) == _json_value_key(source):
        return True
    if isinstance(target, list) and isinstance(source, list):
        if len(target) != len(source):
            return False
        return all(nested_required_subset_only(left, right, under_nonmonotonic)
                   for left, right in zip(target, source))
    if not isinstance(target, dict) or not isinstance(source, dict):
        return False
    target_required = _string_list_set(target.get("required", []))
    source_required = _string_list_set(source.get("required", []))
    if target_required is None or source_required is None:
        return False
    if under_nonmonotonic:
        if target_required != source_required:
            return False
    elif not target_required <= source_required:
        return False
    target_keys = set(target) - {"required"}
    source_keys = set(source) - {"required"}
    if target_keys != source_keys:
        return False
    max_contains = "maxContains" in target_keys
    for key in target_keys:
        if key in _LITERAL_VALUE_KEYWORDS:
            if _json_value_key(target[key]) != _json_value_key(source[key]):
                return False
            continue
        nonmonotonic = (under_nonmonotonic
                        or key in _NONMONOTONIC_REQUIRED_KEYWORDS
                        or (key == "contains" and max_contains))
        if not nested_required_subset_only(target[key], source[key], nonmonotonic):
            return False
    return True


def drop_guaranteed_nested_required(schema, guaranteed):
    """Drop nested `required` names `guaranteed(prop_path)` already imposes.

    `guaranteed` receives a tuple of property names from this schema down to
    the nested object. Top-level `required` stays for the caller. Schemas
    under `oneOf`, `not` or `if` stay intact: removing a name there can hide
    a constraint the enclosing requirement does not cover.
    """
    def walk(node, prop_path):
        if not isinstance(node, dict):
            return node
        result = {}
        for key, value in node.items():
            if key == "required" and prop_path and isinstance(value, list):
                covered = guaranteed(prop_path)
                kept = [name for name in value if name not in covered]
                if kept:
                    result[key] = kept
                continue
            if key == "properties" and isinstance(value, dict):
                result[key] = {
                    name: walk(child, prop_path + (name,)) if isinstance(child, dict) else child
                    for name, child in value.items()
                }
                continue
            if key in ("allOf", "anyOf") and isinstance(value, list):
                result[key] = [walk(child, prop_path) if isinstance(child, dict) else child
                               for child in value]
                continue
            result[key] = value
        return result

    return walk(schema, ())


def schema_required_names(schema):
    """Collect required property names anywhere in an alternative branch."""
    if isinstance(schema, list):
        return set().union(*(schema_required_names(value) for value in schema))
    if not isinstance(schema, dict):
        return set()
    required = schema.get("required", [])
    names = set(required) if isinstance(required, list) else set()
    for value in schema.values():
        names.update(schema_required_names(value))
    return names


def schema_property_names(schema):
    """Top-level property names one alternative branch declares."""
    properties = schema.get("properties") if isinstance(schema, dict) else None
    return set(properties) if isinstance(properties, dict) else set()


def schema_same_except_enums(before, after):
    """Whether two branches are structurally identical apart from enum values.

    Dict keys must match exactly and every non-enum value must be equal;
    enum lists may differ in either direction. Pairing such branches lets
    the enum comparison classifies the direction:
    widening is additive (outside oneOf), narrowing reports removed values.
    """
    if isinstance(before, dict) and isinstance(after, dict):
        if set(before) != set(after):
            return False
        for key, old_value in before.items():
            new_value = after[key]
            if key == "enum":
                if not isinstance(old_value, list) or not isinstance(new_value, list):
                    return False
            elif not schema_same_except_enums(old_value, new_value):
                return False
        return True
    if isinstance(before, list) and isinstance(after, list):
        return (len(before) == len(after)
                and all(schema_same_except_enums(old, new)
                        for old, new in zip(before, after)))
    return _json_value_key(before) == _json_value_key(after)


def match_schema_alternatives(before, after, allow_single_remainder=True):
    """Map unchanged, tightened or edited old alternatives to their new positions."""
    matches, old_left, new_left = {}, set(range(len(before))), set(range(len(after)))
    before_json = [_json_value_key(branch) for branch in before]
    after_json = [_json_value_key(branch) for branch in after]

    # Exact branch content is the strongest identity and handles insertions or
    # reorderings without relying on array positions.
    for old_index, encoded in enumerate(before_json):
        candidates = [index for index in new_left if after_json[index] == encoded]
        if candidates:
            new_index = min(candidates, key=lambda index: (abs(index - old_index), index))
            matches[new_index] = old_index
            old_left.remove(old_index)
            new_left.remove(new_index)

    # A branch whose enum gained or lost values differs in whole-value
    # identity but is the same branch structurally. Pair those next so the
    # enum diff, not alternative removal, decides the classification.
    candidates = []
    for old_index in old_left:
        for new_index in new_left:
            if schema_same_except_enums(before[old_index], after[new_index]):
                candidates.append((-abs(old_index - new_index), old_index, new_index))
    for _, old_index, new_index in sorted(candidates, reverse=True):
        if old_index in old_left and new_index in new_left:
            matches[new_index] = old_index
            old_left.remove(old_index)
            new_left.remove(new_index)

    # A tightening changes `required` but keeps at least one required property
    # from the original branch. Pair those remaining branches by shared
    # constraints, preferring the same non-required schema shape.
    before_required = [schema_required_names(branch) for branch in before]
    after_required = [schema_required_names(branch) for branch in after]
    before_shapes = [_json_value_key(schema_without_required(branch))
                     for branch in before]
    after_shapes = [_json_value_key(schema_without_required(branch))
                    for branch in after]
    candidates = []
    for old_index in old_left:
        for new_index in new_left:
            overlap = len(before_required[old_index] & after_required[new_index])
            same_shape = before_shapes[old_index] == after_shapes[new_index]
            if overlap or (same_shape and
                           (not before_required[old_index] or not after_required[new_index])):
                candidates.append((same_shape, overlap,
                                   -abs(old_index - new_index), old_index, new_index))
    for _, _, _, old_index, new_index in sorted(candidates, reverse=True):
        if old_index in old_left and new_index in new_left:
            matches[new_index] = old_index
            old_left.remove(old_index)
            new_left.remove(new_index)

    # An edit can change both the required names and the shape of a branch.
    # Pair the leftovers that still share property names, most shared first;
    # otherwise the edited branch reads as inserted and its removed or newly
    # required properties go unreported.
    before_properties = [schema_property_names(branch) for branch in before]
    after_properties = [schema_property_names(branch) for branch in after]
    candidates = []
    for old_index in old_left:
        for new_index in new_left:
            shared = len(before_properties[old_index] & after_properties[new_index])
            if shared:
                candidates.append((shared, -abs(old_index - new_index), old_index, new_index))
    for _, _, old_index, new_index in sorted(candidates, reverse=True):
        if old_index in old_left and new_index in new_left:
            matches[new_index] = old_index
            old_left.remove(old_index)
            new_left.remove(new_index)

    # With just one branch left on each side, an edit can replace every
    # property name. Pair that remainder after the stronger identity matches;
    # extra inserted branches stay unmatched, and multiple leftovers remain
    # ambiguous rather than being paired by position.
    if allow_single_remainder and len(old_left) == len(new_left) == 1:
        matches[next(iter(new_left))] = next(iter(old_left))
    return matches


def remap_alternative_path(path, path_map):
    """Translate current branch prefixes to their matched baseline prefixes."""
    if not path_map:
        return path
    # One substitution pass: replacing each prefix in turn would chain a swapped
    # pair (0 to 1, then 1 to 0) back onto itself. Longer prefixes match first.
    pattern = "|".join(re.escape(current) for current in sorted(path_map, key=len, reverse=True))
    return re.sub(pattern, lambda match: path_map[match.group(0)], path)


def under_unmatched_alternative(path, unmatched):
    return any(path.startswith(prefix) for prefix in unmatched)


def _pair_location_applicators(group_after, group_before, before_alts, keyword, path_map):
    """Pair same-keyword applicators at one instance location by identity then branch overlap."""
    assignments = {}
    used_before = set()
    for ap_idx, (parent, _) in enumerate(group_after):
        baseline_parent = remap_alternative_path(parent, path_map)
        if (baseline_parent, keyword) in before_alts:
            assignments[ap_idx] = baseline_parent
            used_before.add(baseline_parent)

    unpaired_after = [
        (ap_idx, parent, branches)
        for ap_idx, (parent, branches) in enumerate(group_after)
        if ap_idx not in assignments
    ]
    unpaired_before = [
        (bp_idx, bp, branches)
        for bp_idx, (bp, branches) in enumerate(group_before)
        if bp not in used_before
    ]
    if len(unpaired_after) == 1 and len(unpaired_before) == 1:
        ap_idx = unpaired_after[0][0]
        assignments[ap_idx] = unpaired_before[0][1]
    elif unpaired_after and unpaired_before:
        candidates = []
        for ap_idx, _, new_branches in unpaired_after:
            for bp_idx, bp, old_branches in unpaired_before:
                matches = match_schema_alternatives(
                    old_branches, new_branches, allow_single_remainder=False)
                if not matches:
                    continue
                exact_count = sum(
                    1 for new_i, old_i in matches.items()
                    if _json_value_key(old_branches[old_i]) == _json_value_key(new_branches[new_i])
                )
                full_exact = exact_count == len(old_branches) == len(new_branches)
                unmatched_count = (
                    (len(old_branches) - len(matches))
                    + (len(new_branches) - len(matches))
                )
                candidates.append((
                    full_exact, exact_count, len(matches), -unmatched_count,
                    -ap_idx, -bp_idx, ap_idx, bp,
                ))
        used_ap = set()
        for *_, ap_idx, bp in sorted(candidates, reverse=True):
            if ap_idx not in used_ap and bp not in used_before:
                assignments[ap_idx] = bp
                used_ap.add(ap_idx)
                used_before.add(bp)
    return assignments


def alternative_path_map(before, after):
    """Pair anyOf/oneOf/allOf branches by content; track inserted and removed alternatives.

    Returns (path_map, unmatched, removed, paired): `path_map` translates a
    surviving current branch prefix to its baseline prefix (and maps newly
    inserted `allOf` branches to non-colliding synthetic prefixes),
    `unmatched` holds inserted `anyOf`/`oneOf` current branch prefixes,
    `removed` holds (baseline prefix, keyword) pairs for `anyOf`/`oneOf` with
    no surviving counterpart (outermost only), and `paired` holds the
    (current, baseline) applicator identities `(parent, keyword)` that the
    comparison treats as the same `anyOf`/`oneOf`. Sibling applicators of one
    keyword at the same flattened instance location stay distinct: each is a
    separate conjunct, so only its own counterpart counts as surviving.
    """
    path_map, unmatched = {}, set()
    matched_baseline = set()
    paired = set()
    alternatives = after.get("alternatives", {})
    before_alts = before.get("alternatives", {})
    allof_after = after.get("allof_branches", {})
    allof_before = before.get("allof_branches", {})

    def loc_path(raw):
        return re.sub(r"\{allOf(?:_new_)?\d+\}", "", raw)

    # Group by non-allOf nesting depth so all allOf wrappers at a depth resolve
    # before sibling anyOf/oneOf applicators at the same instance location pair.
    depths = {}
    for parent, branches in sorted(allof_after.items(), key=lambda item: (item[0].count("{"), item[0])):
        depths.setdefault(loc_path(parent).count("{"), {"allOf": [], "alts": []})["allOf"].append(
            (parent, branches))
    for (parent, keyword), branches in sorted(
            alternatives.items(), key=lambda item: (item[0][0].count("{"), item[0][0], item[0][1])):
        depths.setdefault(loc_path(parent).count("{"), {"allOf": [], "alts": []})["alts"].append(
            (parent, keyword, branches))

    for depth in sorted(depths):
        for parent, new_branches in depths[depth]["allOf"]:
            baseline_parent = remap_alternative_path(parent, path_map)
            old_branches = ([] if under_unmatched_alternative(parent, unmatched)
                            else allof_before.get(baseline_parent, []))
            matches = match_schema_alternatives(old_branches, new_branches)
            for new_index in range(len(new_branches)):
                current = f"{parent}{{allOf{new_index}}}"
                if new_index in matches:
                    path_map[current] = f"{baseline_parent}{{allOf{matches[new_index]}}}"
                else:
                    # Keep newly added allOf branches in location aggregation while
                    # preventing raw-path collisions against before's {allOf0}..{allOfN}.
                    path_map[current] = f"{baseline_parent}{{allOf_new_{new_index}}}"

        groups = {}
        for parent, keyword, new_branches in depths[depth]["alts"]:
            if under_unmatched_alternative(parent, unmatched):
                for new_index in range(len(new_branches)):
                    unmatched.add(f"{parent}{{{keyword}{new_index}}}")
                continue
            parent_loc = loc_path(remap_alternative_path(parent, path_map))
            groups.setdefault((parent_loc, keyword), []).append((parent, new_branches))

        for (parent_loc, keyword), group_after in sorted(groups.items()):
            group_before = [
                (bp, branches)
                for (bp, kw), branches in sorted(before_alts.items())
                if kw == keyword and loc_path(bp) == parent_loc
            ]
            assignments = _pair_location_applicators(
                group_after, group_before, before_alts, keyword, path_map)
            for ap_idx, (parent, new_branches) in enumerate(group_after):
                if ap_idx in assignments:
                    baseline_parent = assignments[ap_idx]
                    old_branches = before_alts[(baseline_parent, keyword)]
                    paired.add(((parent, keyword), (baseline_parent, keyword)))
                    matches = match_schema_alternatives(old_branches, new_branches)
                    # A single-remainder match between disjoint branches can
                    # hide a removal when another conjunct's branch flattens
                    # to the same location. Keep that removal separate.
                    if len(group_before) > 1 or len(group_after) > 1:
                        strong = match_schema_alternatives(
                            old_branches, new_branches, allow_single_remainder=False)
                        matches = {new_i: old_i for new_i, old_i in matches.items()
                                   if new_i in strong or not schemas_disjoint(
                                       old_branches[old_i], new_branches[new_i])}
                else:
                    baseline_parent = remap_alternative_path(parent, path_map)
                    matches = {}
                for new_index in range(len(new_branches)):
                    current = f"{parent}{{{keyword}{new_index}}}"
                    if new_index in matches:
                        baseline = f"{baseline_parent}{{{keyword}{matches[new_index]}}}"
                        path_map[current] = baseline
                        matched_baseline.add(baseline)
                    else:
                        unmatched.add(current)

    branch_content = {}
    for (parent, keyword), branches in before_alts.items():
        for old_index, branch in enumerate(branches):
            branch_content[f"{parent}{{{keyword}{old_index}}}"] = (parent, keyword, branch)
    surviving_content = set()
    for baseline in matched_baseline:
        if baseline in branch_content:
            parent, keyword, branch = branch_content[baseline]
            surviving_content.add((parent, keyword, _json_value_key(branch)))
    paired_current = {current for current, _ in paired}
    paired_baseline = {baseline for _, baseline in paired}
    new_applicator_locs = {
        loc_path(remap_alternative_path(parent, path_map))
        for parent, keyword in alternatives
        if (keyword in ("anyOf", "oneOf")
            and (parent, keyword) not in paired_current
            and not under_unmatched_alternative(parent, unmatched))
    }
    removed = []
    for baseline in sorted(branch_content,
                           key=lambda path: (path.count("{"), path)):
        parent, keyword, branch = branch_content[baseline]
        if baseline in matched_baseline:
            continue
        if under_unmatched_alternative(baseline, {path for path, _ in removed}):
            continue
        # Removing a whole unpaired anyOf/oneOf relaxes the schema unless it
        # sits inside an outer oneOf or an unpaired new applicator sits at the
        # same instance location (such as replacing anyOf with oneOf).
        parent_loc = loc_path(parent)
        if (parent, keyword) not in paired_baseline:
            inside_outer_oneof = re.search(r"\{oneOf\d+\}", parent) is not None
            if not inside_outer_oneof and parent_loc not in new_applicator_locs:
                continue
        # Deduping identical branches changes nothing for anyOf and only
        # admits input for oneOf, so an identical survivor keeps it additive.
        if (parent, keyword, _json_value_key(branch)) in surviving_content:
            continue
        removed.append((baseline, keyword))
    return path_map, unmatched, removed, paired


def _schema_type_names(schema):
    if isinstance(schema, dict) and "type" in schema:
        names = schema["type"]
        return set(names) if isinstance(names, list) else {names}
    return None


def _schema_enum_values(schema):
    if isinstance(schema, dict) and isinstance(schema.get("enum"), list):
        return schema["enum"]
    return None


def _json_value_key(value):
    """Compare JSON values using JSON Schema's numeric equality rules."""
    if isinstance(value, bool):
        return ("boolean", value)
    if value is None:
        return ("null",)
    if isinstance(value, (int, float)):
        return ("number", Decimal(str(value)))
    if isinstance(value, str):
        return ("string", value)
    if isinstance(value, list):
        return ("array", tuple(_json_value_key(item) for item in value))
    if isinstance(value, dict):
        return ("object", tuple(sorted((key, _json_value_key(item))
                                        for key, item in value.items())))
    return (type(value).__name__, value)


def _json_key_display(key):
    """Render a `_json_value_key` back as JSON for report details."""
    kind = key[0]
    if kind == "boolean":
        return "true" if key[1] else "false"
    if kind == "null":
        return "null"
    if kind == "number":
        number = key[1]
        return str(int(number)) if number == number.to_integral_value() else str(float(number))
    if kind == "string":
        return json.dumps(key[1])
    if kind == "array":
        return "[" + ", ".join(_json_key_display(item) for item in key[1]) + "]"
    if kind == "object":
        return "{" + ", ".join(
            f"{json.dumps(name)}: {_json_key_display(item)}" for name, item in key[1]) + "}"
    return json.dumps(str(key[1]))


def _json_type_name(value):
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "integer" if value.is_integer() else "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    return "object"


def _json_value_matches_types(value, names):
    name = _json_type_name(value)
    return name in names or (name == "integer" and "number" in names)


def _schema_const_value(schema):
    if isinstance(schema, dict) and "const" in schema:
        return _json_value_key(schema["const"])
    return None


def schemas_disjoint(first, second):
    """Whether two schemas provably accept no common instance.

    Conservative: returns False (possibly overlapping) unless a direct
    contradiction is found — disjoint declared types, enum or const values
    that cannot match the other branch's enum, const or declared type,
    incompatible constraints on a required property of an object, or a
    required property a closed object forbids.
    """
    if isinstance(first, bool) or isinstance(second, bool):
        # `false` accepts nothing; `true` overlaps everything.
        return first is False or second is False
    if not isinstance(first, dict) or not isinstance(second, dict):
        return False
    first_types, second_types = _schema_type_names(first), _schema_type_names(second)
    if (first_types is not None and second_types is not None
            and not (first_types & second_types
                     or ("integer" in first_types and "number" in second_types)
                     or ("number" in first_types and "integer" in second_types))):
        return True
    first_enum, second_enum = _schema_enum_values(first), _schema_enum_values(second)
    if (first_enum is not None and second_enum is not None
            and not any(_json_value_key(left) == _json_value_key(right)
                        for left in first_enum for right in second_enum)):
        return True
    for enum_values, other_types in ((first_enum, second_types), (second_enum, first_types)):
        if enum_values is not None and other_types is not None:
            if not any(_json_value_matches_types(value, other_types)
                       for value in enum_values):
                return True
    for schema, other_types in ((first, second_types), (second, first_types)):
        if "const" in schema and other_types is not None:
            if not _json_value_matches_types(schema["const"], other_types):
                return True
    first_const, second_const = _schema_const_value(first), _schema_const_value(second)
    if first_const is not None and second_const is not None and first_const != second_const:
        return True
    for const, enum_values in ((first_const, second_enum), (second_const, first_enum)):
        if (const is not None and enum_values is not None
                and not any(const == _json_value_key(value) for value in enum_values)):
            return True
    first_props = first.get("properties") if isinstance(first.get("properties"), dict) else {}
    second_props = second.get("properties") if isinstance(second.get("properties"), dict) else {}
    if first_types == {"object"} or second_types == {"object"}:
        first_required = set(first.get("required", [])) if isinstance(
            first.get("required"), list) else set()
        second_required = set(second.get("required", [])) if isinstance(
            second.get("required"), list) else set()
        for name in first_props.keys() & second_props.keys():
            if (name in first_required or name in second_required
                    ) and schemas_disjoint(first_props[name], second_props[name]):
                return True
    for owner, other in ((first, second), (second, first)):
        owner_patterns = owner.get("patternProperties")
        if (_schema_type_names(owner) == {"object"}
                and owner.get("additionalProperties") is False
                and isinstance(owner.get("properties"), dict)):
            if isinstance(owner_patterns, dict) and owner_patterns:
                continue
            required = other.get("required")
            required = set(required) if isinstance(required, list) else set()
            if not required <= set(owner["properties"]):
                return True
    return False


def translated_facts(values, path_map, unmatched):
    result = {}
    for path, value in values.items():
        if not under_unmatched_alternative(path, unmatched):
            result[remap_alternative_path(path, path_map)] = value
    return result


