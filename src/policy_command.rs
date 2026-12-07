use std::time::Duration;

use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Ask the tree's `rules/<rule>.ts` for a decision about `request`, given the
/// engine's observation `state`. The engine enforces the answer.
pub(crate) fn decide<T: DeserializeOwned>(
    rule: &str,
    state: &impl Serialize,
    request: &impl Serialize,
) -> Result<T> {
    crate::tree::decide(rule, state, request, TIMEOUT)
}
