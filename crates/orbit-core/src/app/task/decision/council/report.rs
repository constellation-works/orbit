//! What the council approved beside what the operator did (operator acts §9):
//! which of its approvals the operator reversed, and how often the two agreed
//! on a request the operator answered.

use orbit_common::OrbitError;
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ACT_COUNCIL_APPROVE, ActCouncilState, DecisionGate, DecisionRequest,
};
use serde_json::{Value, json};

use super::ActCouncils;
use crate::app::task::decision::listing::list_decision_requests;

/// Matches out of observations.
#[derive(Default)]
struct Agreement {
    total: usize,
    agreed: usize,
}

impl Agreement {
    fn json(&self) -> Value {
        json!({
            "total": self.total,
            "agreed": self.agreed,
            "share": (self.total > 0).then(|| self.agreed as f64 / self.total as f64),
        })
    }

    fn record(&mut self, agreed: bool) {
        self.total += 1;
        self.agreed += usize::from(agreed);
    }
}

impl ActCouncils<'_> {
    /// The council's record beside the operator's, over every act request of
    /// this workspace a council sat on and the operator answered.
    ///
    /// A council agrees with the operator on a request when both approve the
    /// option it judged or neither does: a council that handed the request up,
    /// or had not finished when the operator pressed, did not approve. The
    /// request counts are split by the kinds of the judged option's acts. Each
    /// ballot is compared the same way and split by whether its member shares
    /// the raiser's model family.
    pub(crate) fn report(&self) -> Result<Value, OrbitError> {
        let rt = self.0;
        let mut requests = Agreement::default();
        let mut cells = [[0usize; 2]; 2];
        let mut kinds: std::collections::BTreeMap<&'static str, Agreement> = Default::default();
        let mut same = Agreement::default();
        let mut different = Agreement::default();
        let mut unknown = Agreement::default();
        let mut council_answered = 0usize;
        for request in list_decision_requests(rt, Some(DecisionGate::ActRequest), None, true)? {
            let Some(council) = request.act_council.as_deref() else {
                continue;
            };
            let Some(resolution) = request.resolution.as_ref() else {
                continue;
            };
            if resolution.answered_by == ACT_COUNCIL_ACTOR {
                council_answered += 1;
                continue;
            }
            if resolution.is_automation_answer() {
                continue;
            }
            let operator_approved = resolution.answer_id == council.answer_id;
            let council_approved = council.state == ActCouncilState::Approved;
            let agreed = operator_approved == council_approved;
            requests.record(agreed);
            cells[usize::from(council_approved)][usize::from(operator_approved)] += 1;
            for kind in judged_kinds(&request, &council.answer_id) {
                kinds.entry(kind).or_default().record(agreed);
            }
            for ballot in &council.panel.ballots {
                let group = match ballot.same_family {
                    Some(true) => &mut same,
                    Some(false) => &mut different,
                    None => &mut unknown,
                };
                group.record((ballot.answer_id == ACT_COUNCIL_APPROVE) == operator_approved);
            }
        }
        Ok(json!({
            // An approval that answered its request has started its acts, so
            // what the operator can still reverse is one that did not: the
            // operator answered the request another way.
            "council_approvals": council_answered + cells[1][1] + cells[1][0],
            "operator_reversals": cells[1][0],
            "requests": requests.json(),
            "outcomes": {
                "both_approved": cells[1][1],
                "council_approved_operator_did_not": cells[1][0],
                "operator_approved_council_did_not": cells[0][1],
                "neither_approved": cells[0][0],
            },
            "by_kind": kinds
                .iter()
                .map(|(kind, agreement)| ((*kind).to_string(), agreement.json()))
                .collect::<serde_json::Map<_, _>>(),
            "ballots": {
                "same_family": same.json(),
                "different_family": different.json(),
                "unknown_family": unknown.json(),
            },
            "council_answered": council_answered,
        }))
    }
}

/// The distinct act kinds of the option a council judged.
fn judged_kinds(request: &DecisionRequest, answer_id: &str) -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = request
        .answer(answer_id)
        .map(|answer| answer.acts.iter().map(|act| act.kind()).collect())
        .unwrap_or_default();
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}
