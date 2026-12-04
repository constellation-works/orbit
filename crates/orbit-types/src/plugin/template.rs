//! The template variables a manifest may use in a path or link URL:
//! `{{workspace}}`, `{{plugin_root}}`, `{{plugin_state}}` and
//! `{{config.<key>}}`, and nothing else (design §2).

use std::collections::BTreeMap;

use super::manifest::PluginManifestError;

/// Names a manifest path may reference. `config` is keyed by `<key>` from
/// `{{config.<key>}}`; a key that is absent is a rendering error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginTemplateVars {
    pub workspace: Option<String>,
    pub plugin_root: String,
    pub plugin_state: String,
    pub config: BTreeMap<String, String>,
}

/// One piece of text split on the `{{…}}` reference syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TemplateSegment<'a> {
    /// Text outside any reference; never empty.
    Literal(&'a str),
    /// A closed reference: `span` is the original `{{…}}` text and `name` the
    /// trimmed text between the delimiters.
    Reference { span: &'a str, name: &'a str },
    /// A `{{` with no matching `}}`, with everything after it. Always the last
    /// segment.
    Unclosed(&'a str),
}

/// Split `text` into literal runs, closed references and an unclosed tail, in
/// order. Callers choose how to render each and what an unknown name or an
/// unclosed tail means.
pub(super) fn scan_template(text: &str) -> impl Iterator<Item = TemplateSegment<'_>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let Some(start) = rest.find("{{") else {
            return Some(TemplateSegment::Literal(std::mem::take(&mut rest)));
        };
        if start > 0 {
            let (literal, tail) = rest.split_at(start);
            rest = tail;
            return Some(TemplateSegment::Literal(literal));
        }
        let after = &rest[2..];
        let Some(end) = after.find("}}") else {
            return Some(TemplateSegment::Unclosed(std::mem::take(&mut rest)));
        };
        let (span, tail) = rest.split_at(end + 4);
        rest = tail;
        Some(TemplateSegment::Reference {
            span,
            name: after[..end].trim(),
        })
    })
}

/// Whether `text` contains a `{{` with no matching `}}`. `render_template`
/// would otherwise splice the literal, unclosed tail into its output — a
/// typo'd `{{workspace` becomes a real path component instead of a refusal.
fn has_unterminated_reference(text: &str) -> bool {
    scan_template(text).any(|segment| matches!(segment, TemplateSegment::Unclosed(_)))
}

/// Every `{{…}}` reference in `text`, in order.
pub fn template_references(text: &str) -> Vec<String> {
    scan_template(text)
        .filter_map(|segment| match segment {
            TemplateSegment::Reference { name, .. } => Some(name.to_string()),
            _ => None,
        })
        .collect()
}

/// Whether `reference` is one of the four allowed forms.
pub fn is_allowed_template_reference(reference: &str) -> bool {
    matches!(reference, "workspace" | "plugin_root" | "plugin_state")
        || reference
            .strip_prefix("config.")
            .is_some_and(|key| !key.is_empty() && !key.contains('.'))
}

/// Reject any reference outside the allowed set; `field` names the manifest
/// key for the diagnostic.
pub fn validate_template(text: &str, field: &str) -> Result<(), PluginManifestError> {
    if has_unterminated_reference(text) {
        return Err(PluginManifestError::new(
            field,
            format!(
                "'{text}' has an unterminated '{{{{' template reference; every '{{{{' must be \
                 closed with '}}}}'"
            ),
        ));
    }
    for reference in template_references(text) {
        if !is_allowed_template_reference(&reference) {
            return Err(PluginManifestError::new(
                field,
                format!(
                    "'{text}' uses the template variable '{{{{{reference}}}}}'; only \
                     {{{{workspace}}}}, {{{{plugin_root}}}}, {{{{plugin_state}}}} and \
                     {{{{config.<key>}}}} are allowed"
                ),
            ));
        }
    }
    Ok(())
}

/// Substitute every reference. A reference the caller cannot resolve — no
/// workspace in this context, or a config key the plugin never declared —
/// is an error naming it, never an empty string spliced into a path.
pub fn render_template(
    text: &str,
    vars: &PluginTemplateVars,
    field: &str,
) -> Result<String, PluginManifestError> {
    validate_template(text, field)?;
    let mut out = String::with_capacity(text.len());
    for segment in scan_template(text) {
        match segment {
            TemplateSegment::Literal(literal) | TemplateSegment::Unclosed(literal) => {
                out.push_str(literal);
            }
            TemplateSegment::Reference { name, .. } => {
                out.push_str(&resolve_reference(name, text, vars, field)?);
            }
        }
    }
    Ok(out)
}

fn resolve_reference(
    reference: &str,
    text: &str,
    vars: &PluginTemplateVars,
    field: &str,
) -> Result<String, PluginManifestError> {
    Ok(match reference {
        "workspace" => vars.workspace.clone().ok_or_else(|| {
            PluginManifestError::new(
                field,
                format!("'{text}' needs {{{{workspace}}}}, but this call has no workspace"),
            )
        })?,
        "plugin_root" => vars.plugin_root.clone(),
        "plugin_state" => vars.plugin_state.clone(),
        other => {
            let key = other.strip_prefix("config.").unwrap_or(other);
            vars.config.get(key).cloned().ok_or_else(|| {
                PluginManifestError::new(
                    field,
                    format!(
                        "'{text}' references {{{{config.{key}}}}}, but the plugin declares \
                         no default for config key '{key}'"
                    ),
                )
            })?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{TemplateSegment, scan_template};

    #[test]
    fn scanner_splits_literals_references_and_unclosed_tail() {
        let segments: Vec<_> = scan_template("a{{ x }}{{y}} b }} {{z").collect();
        assert_eq!(
            segments,
            vec![
                TemplateSegment::Literal("a"),
                TemplateSegment::Reference {
                    span: "{{ x }}",
                    name: "x"
                },
                TemplateSegment::Reference {
                    span: "{{y}}",
                    name: "y"
                },
                TemplateSegment::Literal(" b }} "),
                TemplateSegment::Unclosed("{{z"),
            ]
        );
        assert_eq!(scan_template("").count(), 0);
    }
}
