//! What became of a write whose answer was lost (docs/protocol-r4-design.md §9.3).
//!
//! A request `(x, e)` is operation ID `x` written with `expect = e` to a target `W`, while the
//! client held instance `i` and `W` at path version `t`. The rule reads only what the tree
//! publishes of `W`: its `op`, its `ops` and, for a session, `heldSince`. The same rule is in
//! `shared/outcome.ts`; both replay `tests/fixtures/protocol-r4-outcome-vectors.json`.

use branchsync_core::{Head, Query, Record, Status, Target};
#[cfg(test)]
use serde::Serialize;

/// One record of a target's log, as far as the rule reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Logged {
    pub id: String,
    pub after: Option<String>,
}

/// What the tree publishes of a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetState {
    pub instance: String,
    /// `op.id`.
    pub op: String,
    /// The revision at which the bridge started holding the session; none for `global` and
    /// `catalog`, which are held for the whole instance.
    pub held_since: Option<u64>,
    pub ops: Vec<Logged>,
}

/// The request and what the client held when it made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub id: String,
    pub expect: String,
    pub instance: String,
    /// The path version of the target the client held.
    pub at: u64,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    /// The bridge restarted: whether the request was admitted is lost.
    Restarted,
    /// The session was released and held again.
    Released,
    /// `e` is older than the log remembers.
    Expired,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum Outcome {
    /// It took effect; `record` is its ID in the log.
    Admitted {
        record: String,
    },
    /// Another operation replaced `e`: it can never be admitted.
    Superseded,
    /// Not admitted yet: a delayed copy may still be.
    Open,
    Unknown {
        reason: Reason,
    },
}

impl Request {
    fn check<'a>(
        &self,
        instance: &str,
        target: Option<&'a Target>,
    ) -> branchsync_core::Outcome<'a> {
        let query = Query {
            instance: self.instance.clone(),
            expect: self.expect.clone(),
            at: self.at,
        };
        branchsync_core::outcome(instance, target, &self.id, &query)
    }
}

impl TargetState {
    /// Only the ID chain participates in resolution. Never serve these skeletal
    /// records: the published ACP record also carries status and error details.
    fn into_target(self) -> Target {
        let head = |id, after| Head {
            id,
            after,
            kind: String::new(),
            status: Status::Completed,
        };
        Target {
            held_since: self.held_since.unwrap_or(0),
            head: head(self.op, None),
            ops: self
                .ops
                .into_iter()
                .map(|r| Record {
                    head: head(r.id, r.after),
                    rev: 0,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
fn outcome(target: &TargetState, request: &Request) -> Outcome {
    use branchsync_core::Outcome as Answer;
    match request.check(&target.instance, Some(&target.clone().into_target())) {
        Answer::Admitted { record } => Outcome::Admitted {
            record: record.head.id.clone(),
        },
        Answer::Open => Outcome::Open,
        Answer::Superseded => Outcome::Superseded,
        Answer::Unknown { reason } => Outcome::Unknown {
            reason: match reason {
                "restarted" => Reason::Restarted,
                "released" => Reason::Released,
                "expired" => Reason::Expired,
                other => panic!("unexpected reason {other}"),
            },
        },
    }
}

/// What the tree publishes of `target`: `global`, `catalog` or `sessions/<id>` (the ID as in a
/// path, escaped). `None` when the target is not in the tree.
pub(crate) fn state_of(tree: &super::tree::Tree, target: &str) -> Option<TargetState> {
    let node = tree.get(&format!("/{target}"))?;
    let op = tree.get(&format!("/{target}/op"))?.as_value()?.0["id"]
        .as_str()?
        .to_string();
    let ops = tree
        .get(&format!("/{target}/ops"))?
        .items()
        .iter()
        .filter_map(|record| {
            let (record, _) = record.as_value()?;
            Some(Logged {
                id: record["id"].as_str()?.to_string(),
                after: record["after"].as_str().map(String::from),
            })
        })
        .collect();
    Some(TargetState {
        instance: tree.instance().to_string(),
        op,
        held_since: node.field("heldSince").and_then(serde_json::Value::as_u64),
        ops,
    })
}

/// The body of `GET /api/v2/targets/{target}/ops/{id}`: the outcome of `request` against the tree,
/// an admitted one with its record. A session the bridge does not hold is one released since the
/// client held it; `None` for a target that does not exist.
pub(crate) fn resolve(
    tree: &super::tree::Tree,
    target: &str,
    request: &Request,
) -> Option<serde_json::Value> {
    let state = state_of(tree, target).map(TargetState::into_target);
    if state.is_none() && !target.starts_with("sessions/") {
        return None;
    }
    let result = request.check(tree.instance(), state.as_ref());
    if let branchsync_core::Outcome::Admitted { record } = result {
        let log = tree.get(&format!("/{target}/ops"))?;
        let held = log
            .items()
            .iter()
            .filter_map(|item| item.as_value())
            .find(|(value, _)| value["id"] == record.head.id);
        return Some(serde_json::json!({ "outcome": "admitted", "record": held?.0 }));
    }
    Some(serde_json::to_value(result).expect("an outcome serializes"))
}

#[cfg(test)]
mod tests;
