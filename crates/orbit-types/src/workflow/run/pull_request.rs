//! The `[pr]` settings an owner decides for every pull request opened in its
//! name, as admission captures them for a claimed leaf.
//!
//! Per-host `.orbit/` configuration is untracked, so a follower's copy can
//! drift from the owner's silently. Like [`super::ValidationGates`], the
//! capture travels in the claim's receipt, outside the pull request's
//! fingerprint. `pr.delivery_authors` stays out: it names the forge logins of
//! the host that asks.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::workflow::{
    ConventionTemplate, DeliveryConventions, MissingSectionPolicy, PrBodyTemplateSource,
    TemplateSurface,
};

/// The eleven live owner-decided `[pr]` keys (plus legacy rolling-upgrade
/// fields). Templates and the section policy travel as configured text, so a
/// value this build cannot read costs that one key and never the whole receipt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestSettings {
    /// `pr.task_url_template`.
    pub task_url_template: Option<String>,
    /// `pr.title_template`.
    pub title_template: Option<String>,
    /// `pr.body_template`: `repo` or a path, read at the delivery's base
    /// revision. The template's text never travels.
    pub body_template: Option<String>,
    /// `pr.agent_sections`.
    pub agent_sections: Vec<String>,
    /// `pr.required_sections`.
    pub required_sections: Vec<String>,
    /// `pr.missing_required_section`.
    pub missing_required_section: String,
    /// `pr.required_fields`.
    pub required_fields: Vec<String>,
    /// `pr.labels`.
    pub labels: Vec<String>,
    /// `pr.task_tag_labels`.
    pub task_tag_labels: Vec<String>,
    /// `pr.task_type_labels`.
    pub task_type_labels: BTreeMap<String, String>,
    /// `pr.reviewers`.
    pub reviewers: Vec<String>,
    /// Retired `pr.publish_held_task_text` wire field, always emitted `false`.
    /// Retained with `#[serde(default)]` for rolling distributed upgrades:
    /// older followers expect the field on the wire, and older owners may
    /// still send `true`, which [`Self::apply`] refuses to honor.
    #[serde(default)]
    pub publish_held_task_text: bool,
    /// The tags whose task text stays unpublished, from the owner's
    /// `workflow.approval_hold_tags`. A follower's own list must not widen
    /// what of the owner's tasks becomes public.
    pub withheld_text_tags: Vec<String>,
}

impl PullRequestSettings {
    /// The settings a host's own configuration resolved to.
    #[must_use]
    pub fn of(conventions: &DeliveryConventions, task_url_template: Option<&str>) -> Self {
        Self {
            task_url_template: task_url_template.map(ToOwned::to_owned),
            title_template: conventions
                .pr_title
                .as_ref()
                .map(|template| template.source().to_string()),
            body_template: conventions
                .pr_body
                .as_ref()
                .map(|source| source.setting().to_string()),
            agent_sections: conventions.agent_sections.clone(),
            required_sections: conventions.required_sections.clone(),
            missing_required_section: conventions.missing_section.as_str().to_string(),
            required_fields: conventions.required_fields.clone(),
            labels: conventions.labels.clone(),
            task_tag_labels: conventions.task_tag_labels.clone(),
            task_type_labels: conventions.task_type_labels.clone(),
            reviewers: conventions.reviewers.clone(),
            publish_held_task_text: false,
            withheld_text_tags: conventions.withheld_text_tags.clone(),
        }
    }

    /// Put these settings in place of a follower's own. Returns each key whose
    /// value this build cannot read; that key keeps the follower's value.
    pub fn apply(
        &self,
        conventions: &mut DeliveryConventions,
        task_url_template: &mut Option<String>,
    ) -> Vec<&'static str> {
        let mut unread = Vec::new();
        task_url_template.clone_from(&self.task_url_template);
        match self
            .title_template
            .as_deref()
            .map(|raw| ConventionTemplate::parse("pr.title_template", raw, TemplateSurface::Text))
            .transpose()
        {
            Ok(title) => conventions.pr_title = title,
            Err(_) => unread.push("pr.title_template"),
        }
        match self
            .body_template
            .as_deref()
            .map(|raw| PrBodyTemplateSource::parse("pr.body_template", raw))
            .transpose()
        {
            Ok(body) => conventions.pr_body = body,
            Err(_) => unread.push("pr.body_template"),
        }
        match MissingSectionPolicy::parse(&self.missing_required_section) {
            Some(policy) => conventions.missing_section = policy,
            None => unread.push("pr.missing_required_section"),
        }
        conventions.agent_sections.clone_from(&self.agent_sections);
        conventions
            .required_sections
            .clone_from(&self.required_sections);
        conventions
            .required_fields
            .clone_from(&self.required_fields);
        conventions.labels.clone_from(&self.labels);
        conventions
            .task_tag_labels
            .clone_from(&self.task_tag_labels);
        conventions
            .task_type_labels
            .clone_from(&self.task_type_labels);
        conventions.reviewers.clone_from(&self.reviewers);
        if self.publish_held_task_text {
            // A legacy owner with retired `pr.publish_held_task_text = true`
            // cleared its `withheld_text_tags`. Refuse to drop this host's
            // held-text privacy tags during rolling upgrades, while still
            // merging any tags the owner listed.
            for tag in &self.withheld_text_tags {
                if !conventions.withheld_text_tags.contains(tag) {
                    conventions.withheld_text_tags.push(tag.clone());
                }
            }
            unread.push("pr.publish_held_task_text");
        } else {
            conventions
                .withheld_text_tags
                .clone_from(&self.withheld_text_tags);
        }
        unread
    }

    /// Each key whose value here, on a replica, differs from the `owner`'s:
    /// one line per key. Empty when they match.
    #[must_use]
    pub fn drift_from(&self, owner: &Self) -> Vec<String> {
        self.shown()
            .into_iter()
            .zip(owner.shown())
            .filter(|((_, replica), (_, owner))| replica != owner)
            .map(|((key, replica), (_, owner))| {
                format!("`pr.{key}` is {replica} here but {owner} on the owner")
            })
            .collect()
    }

    /// The eleven live keys with their values as a message shows them.
    fn shown(&self) -> [(&'static str, String); 11] {
        let text = |value: &Option<String>| {
            value
                .as_deref()
                .map_or_else(|| "unset".to_string(), |value| format!("`{value}`"))
        };
        let list = |values: &[String]| {
            let shown: Vec<_> = values
                .iter()
                .map(|value| format!("`{}`", value.trim()))
                .collect();
            format!("[{}]", shown.join(", "))
        };
        let types: Vec<_> = self
            .task_type_labels
            .iter()
            .map(|(kind, label)| format!("`{kind}` = `{label}`"))
            .collect();
        [
            ("title_template", text(&self.title_template)),
            ("body_template", text(&self.body_template)),
            ("agent_sections", list(&self.agent_sections)),
            ("required_sections", list(&self.required_sections)),
            (
                "missing_required_section",
                format!("`{}`", self.missing_required_section),
            ),
            ("required_fields", list(&self.required_fields)),
            ("labels", list(&self.labels)),
            ("task_tag_labels", list(&self.task_tag_labels)),
            ("task_type_labels", format!("{{{}}}", types.join(", "))),
            ("reviewers", list(&self.reviewers)),
            ("task_url_template", text(&self.task_url_template)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_request_settings_withholds_held_text_across_rolling_upgrades() {
        let mut local = DeliveryConventions {
            withheld_text_tags: vec!["security".into(), "breaking-change".into()],
            ..DeliveryConventions::default()
        };
        let exported = PullRequestSettings::of(&local, None);
        assert!(!exported.publish_held_task_text);
        let wire = serde_json::to_value(&exported).expect("serialize settings");
        // Older followers require `publish_held_task_text` on the wire.
        assert_eq!(wire["publish_held_task_text"], serde_json::json!(false));

        // Future owners omitting the field still deserialize cleanly.
        let mut omitted = wire.clone();
        omitted
            .as_object_mut()
            .expect("object")
            .remove("publish_held_task_text");
        let parsed: PullRequestSettings =
            serde_json::from_value(omitted).expect("deserialize omitted field");
        assert!(!parsed.publish_held_task_text);

        // Legacy owner sending `publish_held_task_text: true` with empty
        // `withheld_text_tags` cannot clear the follower's held-text tags.
        let mut legacy = wire;
        legacy["publish_held_task_text"] = serde_json::json!(true);
        legacy["withheld_text_tags"] = serde_json::json!([]);
        let legacy: PullRequestSettings =
            serde_json::from_value(legacy).expect("deserialize legacy owner");
        let mut task_url = None;
        let unread = legacy.apply(&mut local, &mut task_url);
        assert_eq!(unread, vec!["pr.publish_held_task_text"]);
        assert_eq!(
            local.withheld_text_tags,
            vec!["security".to_string(), "breaking-change".to_string()]
        );
    }
}
