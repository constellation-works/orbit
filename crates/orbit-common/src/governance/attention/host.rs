//! Who a `host_unhealthy` item waits for. Core derives the doctor items and the
//! federated aggregator builds those of hosts it could not read or whose build
//! differs, so the rule both apply lives here.

use orbit_types::tool::AttentionAwaits;
use serde_json::Value;

/// A host warning waits for the operator when a person must sign in
/// (`detail.sign_in_needed`), update credential configuration
/// (`detail.credential_config_needed`), or work stands still because of it
/// (`detail.work_stopped`). Otherwise it is only for whoever looks after the
/// host. A detail that does not say both `sign_in_needed` and `work_stopped`
/// cannot be judged and is the operator's.
pub fn host_unhealthy(detail: &Value) -> AttentionAwaits {
    if detail["sign_in_needed"] == false
        && detail["work_stopped"] == false
        && detail["credential_config_needed"] != true
    {
        AttentionAwaits::Agent
    } else {
        AttentionAwaits::Operator
    }
}
