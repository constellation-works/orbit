//! The on-disk stem and stable slug of a corpus document.

pub(crate) fn numbered_corpus_stem(stem: &str) -> Option<(u16, &str)> {
    let (number, slug) = stem.split_once('-')?;
    if number.len() != 4 || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = number.parse().ok()?;
    (number != 0 && valid_corpus_slug(slug)).then_some((number, slug))
}

pub(crate) fn valid_corpus_slug(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Numbering is evidenced by first_seen in the document frontmatter.
pub(crate) fn has_numbering_metadata(markdown: &str) -> bool {
    markdown
        .strip_prefix("---\n")
        .and_then(|text| text.split_once("\n---\n"))
        .is_some_and(|(frontmatter, _)| {
            frontmatter
                .lines()
                .any(|line| line.starts_with("first_seen:"))
        })
}
