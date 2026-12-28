"""Rule modules backing scripts/rust-style/check-source-style.py."""

from .fix import fix_files
from .lex import (
    MOD_HEAD,
    leading_comments_say_generated,
    lex,
    module_header_end,
    strip_attributes,
)
from .order import (
    body_rows,
    check_item_order,
    impl_target,
    is_std_trait,
    owners,
    parse_items,
)
from .syntax import syntax_spans
from .units import check_blank_lines
from .use_order import check_use_order

__all__ = [
    "MOD_HEAD",
    "body_rows",
    "check_blank_lines",
    "check_item_order",
    "check_use_order",
    "fix_files",
    "impl_target",
    "is_std_trait",
    "leading_comments_say_generated",
    "lex",
    "module_header_end",
    "owners",
    "parse_items",
    "strip_attributes",
    "syntax_spans",
]
