//! What became of a write whose answer was lost (docs/protocol-r4-design.md §9.3).
//!
//! A request `(x, e)` is operation ID `x` written with `expect = e` to a target `W`, while the
//! client held instance `i` and `W` at path version `t`. The rule reads only what the tree
//! publishes of `W`: its `op`, its `ops` and, for a session, `heldSince`. The same rule is in
//! `shared/outcome.ts`; both replay `tests/fixtures/protocol-r4-outcome-vectors.json`.

use branchsync_core::{EntryRef, HeadRef, OutcomeIndex, QueryRef, resolve_outcome};
#[cfg(test)]
use serde::Serialize;

#[cfg(test)]
/// One record of a target's log, as far as the rule reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Logged {
    pub id: String,
    pub after: Option<String>,
}

#[cfg(test)]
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
    fn query(&self) -> QueryRef<'_> {
        QueryRef { instance: &self.instance, expect: &self.expect, at: self.at }
    }
}

#[cfg(test)]
fn outcome(target: &TargetState, request: &Request) -> Outcome {
    use OutcomeIndex as Answer;
    let head = HeadRef { id: &target.op, held_since: target.held_since.unwrap_or(0) };
    let log = target.ops.iter().map(|r| EntryRef { id: &r.id, after: r.after.as_deref() });
    match resolve_outcome(&target.instance, Some(head), log, &request.id, request.query()) {
        Answer::Admitted { index } => Outcome::Admitted { record: target.ops[index].id.clone() },
        Answer::Open => Outcome::Open,
        Answer::Superseded { .. } => Outcome::Superseded,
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

#[cfg(test)]
/// What the tree publishes of `target`: `global`, `catalog` or `sessions/<id>` (the ID as in a
/// path, escaped). `None` when the target is not in the tree.
pub(crate) fn state_of(tree: &super::tree::Tree, target: &str) -> Option<TargetState> {
    let node = tree.get(&format!("/{target}"))?;
    let op = tree.get(&format!("/{target}/op"))?.as_value()?.0["id"].as_str()?.to_string();
    let ops = tree
        .get(&format!("/{target}/ops"))?
        .items()
        .iter()
        .filter_map(|record| {
            let (record, _) = record.as_value()?;
            Some(Logged { id: record["id"].as_str()?.to_string(), after: record["after"].as_str().map(String::from) })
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
pub(crate) fn resolve(tree: &super::tree::Tree, target: &str, request: &Request) -> Option<serde_json::Value> {
    use serde_json::json;
    let node = tree.get(&format!("/{target}"));
    let head = node.and_then(|node| {
        Some(HeadRef {
            id: node.child("op")?.as_value()?.0["id"].as_str()?,
            held_since: node.field("heldSince").and_then(serde_json::Value::as_u64).unwrap_or(0),
        })
    });
    if head.is_none() && !target.starts_with("sessions/") {
        return None;
    }
    let records = node.and_then(|n| n.child("ops")).map_or(&[][..], |n| n.items());
    let log = records.iter().map(|item| {
        let record = item.as_value().expect("operation record").0;
        EntryRef { id: record["id"].as_str().expect("operation ID"), after: record["after"].as_str() }
    });
    Some(match resolve_outcome(tree.instance(), head, log, &request.id, request.query()) {
        OutcomeIndex::Admitted { index } => json!({ "outcome": "admitted", "record": records[index].as_value()?.0 }),
        OutcomeIndex::Open => json!({ "outcome": "open" }),
        OutcomeIndex::Superseded { .. } => json!({ "outcome": "superseded" }),
        OutcomeIndex::Unknown { reason } => json!({ "outcome": "unknown", "reason": reason }),
    })
}

#[cfg(test)]
mod tests;
