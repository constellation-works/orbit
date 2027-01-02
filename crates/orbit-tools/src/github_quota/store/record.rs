use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[cfg(any(test, feature = "test-support"))]
use super::clock::refusal_clock;
use super::types::{
    CallCounts, GithubCaller, GithubQuotaPolicy, QuotaRefusal, QuotaRefusalReason, RateLimitAnswer,
    TRACKED_RESOURCES,
};

/// The counting window used while GitHub's reset time is unknown.
const FALLBACK_WINDOW_SECONDS: u64 = 3600;

/// The longest refresh diagnostic the record keeps.
const MAX_ERROR_CHARS: usize = 240;

/// The most consumer labels one window counts apart; later ones share
/// [`OTHER_CONSUMERS`].
const MAX_CONSUMERS: usize = 48;

/// The label for calls past [`MAX_CONSUMERS`].
pub(super) const OTHER_CONSUMERS: &str = "other";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct QuotaRecord {
    #[serde(default)]
    pub(super) refresh_claimed_at: Option<u64>,
    #[serde(default)]
    pub(super) refresh_generation: u64,
    #[serde(default)]
    pub(super) refresh_in_flight: bool,
    #[serde(default)]
    pub(super) refreshed_at: Option<u64>,
    #[serde(default)]
    pub(super) refresh_error: Option<String>,
    #[serde(default)]
    pub(super) resources: BTreeMap<String, ResourceRecord>,
}

/// Lock-free release marker staged when a clipped probe cannot acquire the
/// record lock before its deadline expires.
#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct ClippedClaimRelease {
    pub(super) generation: u64,
    /// Always written: a claim timestamp, or an explicit `null` for a first
    /// claim. An absent key is ambiguous and must not decode as `null`.
    pub(super) previous_claim: Option<u64>,
}

impl<'de> Deserialize<'de> for ClippedClaimRelease {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ClippedClaimReleaseVisitor;

        impl<'de> serde::de::Visitor<'de> for ClippedClaimReleaseVisitor {
            type Value = ClippedClaimRelease;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a clipped claim release object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut generation = None;
                let mut previous_claim = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "generation" => {
                            if generation.is_some() {
                                return Err(<A::Error as serde::de::Error>::duplicate_field(
                                    "generation",
                                ));
                            }
                            generation = Some(map.next_value()?);
                        }
                        "previous_claim" => {
                            if previous_claim.is_some() {
                                return Err(<A::Error as serde::de::Error>::duplicate_field(
                                    "previous_claim",
                                ));
                            }
                            previous_claim = Some(map.next_value()?);
                        }
                        _ => {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                Ok(ClippedClaimRelease {
                    generation: generation.ok_or_else(|| {
                        <A::Error as serde::de::Error>::missing_field("generation")
                    })?,
                    previous_claim: previous_claim.ok_or_else(|| {
                        <A::Error as serde::de::Error>::missing_field("previous_claim")
                    })?,
                })
            }
        }

        deserializer.deserialize_map(ClippedClaimReleaseVisitor)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct ResourceRecord {
    #[serde(default)]
    pub(super) limit: Option<u64>,
    #[serde(default)]
    pub(super) remaining: Option<u64>,
    #[serde(default)]
    pub(super) reset_epoch_seconds: Option<u64>,
    #[serde(default)]
    pub(super) observed_at: Option<u64>,
    /// No read of the resource leaves the host before this instant.
    #[serde(default)]
    pub(super) held_until: Option<u64>,
    /// `Some(false)` when `held_until` is a reset time GitHub gave,
    /// `Some(true)` when it is this host's own cooldown, and `None` for a
    /// legacy record written without hold provenance (treated as unknown,
    /// never as a confirmed provider reset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) held_by_cooldown: Option<bool>,
    #[serde(default)]
    pub(super) window_ends_at: Option<u64>,
    #[serde(default)]
    pub(super) calls: CallCounts,
    #[serde(default)]
    pub(super) refused: CallCounts,
    /// Reads admitted while an external rate-limit probe was in flight and not
    /// yet committed by [`apply_answer`].
    #[serde(default)]
    pub(super) in_flight_debits: u64,
    /// Calls per consumer label in the current window.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) consumers: BTreeMap<String, u64>,
    /// The current window ran the bucket out: an empty answer or a primary
    /// rate-limit answer set a hold in it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) window_exhausted: bool,
    /// Local debits estimated the remaining quota at zero, without confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) window_estimated_exhausted: bool,
    /// The spend of the latest window that ran the bucket out, kept until
    /// another window does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_exhausted_window: Option<SpendWindow>,
}

impl ResourceRecord {
    /// The observation, while it still describes the current window.
    pub(super) fn current(&self, now: u64) -> Option<(u64, u64, u64)> {
        match (self.limit, self.remaining, self.reset_epoch_seconds) {
            (Some(limit), Some(remaining), Some(reset)) if reset > now => {
                Some((limit, remaining, reset))
            }
            _ => None,
        }
    }

    pub(super) fn active_hold(&self, now: u64) -> Option<u64> {
        self.held_until.filter(|until| *until > now)
    }

    /// Calls GitHub counted in the current window that no guarded call on this
    /// host made: other hosts or processes on the same account, or `gh` run
    /// outside the guard. Known only while the window is GitHub's own (it ends
    /// at the observed reset).
    pub(super) fn untracked_calls(&self) -> Option<u64> {
        let (limit, remaining, reset) = (self.limit?, self.remaining?, self.reset_epoch_seconds?);
        (self.window_ends_at == Some(reset)).then(|| {
            limit
                .saturating_sub(remaining)
                .saturating_sub(self.calls.total())
        })
    }

    /// Whether the counting window ended by `now`.
    pub(super) fn window_ended(&self, now: u64) -> bool {
        self.window_ends_at.is_some_and(|end| now >= end)
    }

    /// Count one admitted call by `caller`, under `consumer` when it is named.
    pub(super) fn count_call(&mut self, caller: GithubCaller, consumer: Option<&str>) {
        self.calls.bump(caller);
        if let Some(consumer) = consumer {
            let label =
                if self.consumers.contains_key(consumer) || self.consumers.len() < MAX_CONSUMERS {
                    consumer
                } else {
                    OTHER_CONSUMERS
                };
            let count = self.consumers.entry(label.to_string()).or_default();
            *count = count.saturating_add(1);
        }
    }

    /// Hold every read until `until`, a time GitHub gave, and mark the window
    /// exhausted.
    pub(super) fn hold_until(&mut self, until: u64) {
        if self.held_until.is_none_or(|held| held <= until) {
            self.held_until = Some(until);
            self.held_by_cooldown = Some(false);
        }
        self.window_exhausted = true;
    }

    /// [`Self::hold_until`] for a cooldown this host chose because GitHub gave
    /// no time. A later hold already in place keeps its own source.
    pub(super) fn cool_down_until(&mut self, until: u64) {
        if self.held_until.is_none_or(|held| held < until) {
            self.held_until = Some(until);
            self.held_by_cooldown = Some(true);
        }
        self.window_exhausted = true;
    }

    /// Empty the counts for a new window, keeping an exhausted window's spend
    /// as [`Self::last_exhausted_window`].
    pub(super) fn close_window(&mut self, now: u64) {
        if self.window_exhausted || self.window_estimated_exhausted {
            self.last_exhausted_window = Some(SpendWindow {
                ended_at: self.window_ends_at.unwrap_or(now),
                calls: self.calls,
                refused: self.refused,
                untracked_calls: self
                    .window_exhausted
                    .then(|| self.untracked_calls())
                    .flatten(),
                estimated: !self.window_exhausted,
                consumers: std::mem::take(&mut self.consumers),
            });
        }
        self.calls = CallCounts::default();
        self.refused = CallCounts::default();
        self.consumers.clear();
        self.window_exhausted = false;
        self.window_estimated_exhausted = false;
    }

    /// Start a new counting window once the current one ended.
    pub(super) fn roll_window(&mut self, now: u64) {
        if self.window_ends_at.is_none_or(|end| now >= end) {
            self.close_window(now);
            self.window_ends_at = Some(
                self.reset_epoch_seconds
                    .filter(|reset| *reset > now)
                    .unwrap_or(now + FALLBACK_WINDOW_SECONDS),
            );
        }
    }

    pub(super) fn refusal(
        &self,
        policy: &GithubQuotaPolicy,
        caller: GithubCaller,
        resource: &str,
        now: u64,
    ) -> Option<QuotaRefusal> {
        #[cfg(any(test, feature = "test-support"))]
        refusal_clock::at_refusal_evaluation();
        if let Some(until) = self.active_hold(now) {
            return Some(QuotaRefusal {
                caller,
                resource: resource.to_string(),
                reason: QuotaRefusalReason::Exhausted,
                resume_epoch_seconds: until,
                local_cooldown: self.held_by_cooldown != Some(false),
                remaining: self.remaining,
                limit: self.limit,
                reserve: 0,
            });
        }
        let (limit, remaining, reset) = self.current(now)?;
        let reserve = policy.reserve_calls(caller, resource, limit);
        (reserve > 0 && remaining <= reserve).then(|| QuotaRefusal {
            caller,
            resource: resource.to_string(),
            reason: QuotaRefusalReason::Reserve,
            resume_epoch_seconds: reset,
            local_cooldown: false,
            remaining: Some(remaining),
            limit: Some(limit),
            reserve,
        })
    }
}

/// What one ended counting window spent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct SpendWindow {
    #[serde(default)]
    pub(super) ended_at: u64,
    #[serde(default)]
    pub(super) calls: CallCounts,
    #[serde(default)]
    pub(super) refused: CallCounts,
    #[serde(default)]
    pub(super) untracked_calls: Option<u64>,
    #[serde(default)]
    pub(super) estimated: bool,
    #[serde(default)]
    pub(super) consumers: BTreeMap<String, u64>,
}

pub(super) fn bounded_error(reason: &str) -> String {
    reason.chars().take(MAX_ERROR_CHARS).collect()
}

pub(super) fn release_clipped_claim(record: &mut QuotaRecord, previous_claim: Option<u64>) {
    // Give the interval back and keep what the record knew. Debits taken
    // during the read were already applied to the known remaining count.
    record.refresh_in_flight = false;
    record.refresh_claimed_at = previous_claim;
    for entry in record.resources.values_mut() {
        entry.in_flight_debits = 0;
    }
}

pub(super) fn apply_answer(
    record: &mut QuotaRecord,
    answer: RateLimitAnswer,
    now: u64,
    claim_generation: u64,
    previous_claim: Option<u64>,
) {
    if !record.refresh_in_flight || record.refresh_generation != claim_generation {
        return;
    }
    if matches!(answer, RateLimitAnswer::Clipped(_)) {
        release_clipped_claim(record, previous_claim);
        return;
    }
    record.refresh_in_flight = false;
    record.refreshed_at = Some(now);
    let observed = match answer {
        RateLimitAnswer::Known(observed) => {
            record.refresh_error = None;
            observed
        }
        RateLimitAnswer::Unknown(reason) | RateLimitAnswer::Clipped(reason) => {
            record.refresh_error = Some(bounded_error(&reason));
            BTreeMap::new()
        }
    };
    for name in TRACKED_RESOURCES {
        let entry = record.resources.entry(name.to_string()).or_default();
        let debits = std::mem::take(&mut entry.in_flight_debits);
        match observed.get(name) {
            Some(quota) => {
                if entry.window_ended(now) {
                    entry.close_window(now);
                }
                if quota.reset_epoch_seconds > now {
                    entry.window_ends_at = Some(quota.reset_epoch_seconds);
                }
                entry.limit = Some(quota.limit);
                let remaining = if entry
                    .active_hold(now)
                    .is_some_and(|until| quota.reset_epoch_seconds <= until)
                {
                    0
                } else {
                    quota.remaining.saturating_sub(debits)
                };
                entry.remaining = Some(remaining);
                if quota.reset_epoch_seconds > now && !entry.window_exhausted {
                    entry.window_estimated_exhausted = remaining == 0 && quota.remaining > 0;
                }
                entry.reset_epoch_seconds = Some(quota.reset_epoch_seconds);
                entry.observed_at = Some(now);
                if quota.remaining == 0 && quota.reset_epoch_seconds > now {
                    entry.hold_until(quota.reset_epoch_seconds);
                }
            }
            None => {
                entry.limit = None;
                entry.remaining = None;
                entry.reset_epoch_seconds = None;
                entry.observed_at = None;
            }
        }
    }
}

/// `epoch` as an RFC 3339 UTC instant.
pub(crate) fn rfc3339(epoch: u64) -> Option<String> {
    let seconds = i64::try_from(epoch).ok()?;
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|instant| instant.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}
