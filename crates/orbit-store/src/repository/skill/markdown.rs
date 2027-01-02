//! SKILL.md frontmatter validation.

use orbit_common::OrbitError;
use serde::Deserialize;
use std::path::Path;

use crate::driver::file::yaml::parse_yaml_with;

#[derive(Debug, Deserialize)]
struct SkillFrontmatter {
    name: Option<String>,
    description: Option<String>,
}

pub(super) fn parse_skill_markdown(raw: &str) -> Result<(), OrbitError> {
    let fm = parse_frontmatter(raw)?;

    let Some(name) = fm.name else {
        return Err(OrbitError::SkillValidation(
            "missing required frontmatter field 'name'".to_string(),
        ));
    };
    if name.trim().is_empty() {
        return Err(OrbitError::SkillValidation(
            "frontmatter field 'name' must not be empty".to_string(),
        ));
    }

    let Some(description) = fm.description else {
        return Err(OrbitError::SkillValidation(
            "missing required frontmatter field 'description'".to_string(),
        ));
    };
    if description.trim().is_empty() {
        return Err(OrbitError::SkillValidation(
            "frontmatter field 'description' must not be empty".to_string(),
        ));
    }

    Ok(())
}

fn parse_frontmatter(raw: &str) -> Result<SkillFrontmatter, OrbitError> {
    let mut lines = raw.lines();
    let Some(first_line) = lines.next() else {
        return Err(OrbitError::SkillValidation(
            "missing frontmatter block".to_string(),
        ));
    };
    if first_line.trim() != "---" {
        return Err(OrbitError::SkillValidation(
            "missing frontmatter block".to_string(),
        ));
    }

    let mut fm_lines: Vec<&str> = Vec::new();
    let mut found_end = false;
    for line in lines {
        if line.trim() == "---" {
            found_end = true;
            break;
        }
        fm_lines.push(line);
    }

    if !found_end {
        return Err(OrbitError::SkillValidation(
            "unterminated frontmatter block".to_string(),
        ));
    }

    let fm_raw = fm_lines.join("\n");
    parse_yaml_with(&fm_raw, Path::new("<skill frontmatter>"), |_, e| {
        OrbitError::SkillValidation(format!("invalid skill frontmatter: {e}"))
    })
}
