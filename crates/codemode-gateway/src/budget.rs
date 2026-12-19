//! R7 per-request budgets.
//!
//! The Host input cap (the whole work line), the downstream receive cap (1 MiB), the 32 downstream messages, the
//! deadline on every downstream wait and `MetadataChanged` on tools/list_changed are enforced by the guard and
//! [`RequestScope`]. This module starts each work request's scope with its 40 s deadline; [`input_fits`] is the
//! handlers' second check on the reserialized arguments alone.

use std::time::Duration;

use rmcp::model::JsonObject;
use tokio::time::Instant;

use crate::downstream::{Downstream, RequestScope};

/// Time from processing start to the end of a work request.
pub const DEADLINE: Duration = Duration::from_secs(40);
pub use crate::guard::INPUT_CAP;

/// Starts a work request's downstream accounting now, with its deadline.
pub fn begin(downstream: &Downstream) -> RequestScope<'_> {
    downstream.begin(Instant::now() + DEADLINE)
}

/// Whether the tool arguments are within the input cap.
pub fn input_fits(arguments: Option<&JsonObject>) -> bool {
    arguments.is_none_or(|a| serde_json::to_vec(a).is_ok_and(|v| v.len() <= INPUT_CAP))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn input_cap_boundary() {
        let args = |len: usize| -> JsonObject {
            // {"a":"…"} is 8 bytes around the string.
            match json!({"a": "x".repeat(len - 8)}) {
                Value::Object(map) => map,
                _ => unreachable!(),
            }
        };
        assert_eq!(
            serde_json::to_vec(&args(INPUT_CAP)).unwrap().len(),
            INPUT_CAP
        );
        assert!(input_fits(None));
        assert!(input_fits(Some(&args(INPUT_CAP))));
        assert!(!input_fits(Some(&args(INPUT_CAP + 1))));
    }
}
