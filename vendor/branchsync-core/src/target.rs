use crate::{random_id, valid_id};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

pub const K: usize = 64;
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Write {
    pub id: String,
    pub expect: String,
    pub kind: String,
    pub args: Value,
}
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Completed,
    Failed,
    Cancelled,
}
#[derive(Serialize, Clone, Debug)]
pub struct Head {
    pub id: String,
    pub after: Option<String>,
    pub kind: String,
    pub status: Status,
}
#[derive(Serialize, Clone, Debug)]
pub struct Record {
    #[serde(flatten)]
    pub head: Head,
    pub rev: u64,
}
pub struct Target {
    pub held_since: u64,
    pub head: Head,
    pub ops: VecDeque<Record>,
}
#[derive(Default)]
pub struct Targets {
    targets: BTreeMap<String, Target>,
    occupied: BTreeMap<String, AdmissionToken>,
}

/// The primary and all records are implicitly locked. Extra locks need not
/// publish a head; an optional expectation guards each additional target.
#[derive(Debug, Default)]
pub struct AdmissionPlan {
    pub locks: BTreeMap<String, Option<String>>,
    pub records: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct AdmissionToken(Arc<AdmissionPlan>);

impl PartialEq for AdmissionToken {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
#[derive(PartialEq, Debug)]
pub enum Error {
    Invalid,
    Stale,
    NotAllowed,
    Missing,
}

#[derive(Serialize, Debug)]
#[serde(tag = "outcome", rename_all = "lowercase")]
pub enum Outcome<'a> {
    Admitted { record: &'a Record },
    Open,
    Superseded,
    Unknown { reason: &'static str },
}
#[derive(Deserialize)]
pub struct Query {
    pub instance: String,
    pub expect: String,
    pub at: u64,
}
#[derive(Clone, Copy, Debug)]
pub struct HeadRef<'a> {
    pub id: &'a str,
    pub held_since: u64,
}
#[derive(Clone, Copy, Debug)]
pub struct EntryRef<'a> {
    pub id: &'a str,
    pub after: Option<&'a str>,
}
#[derive(Clone, Copy, Debug)]
pub struct QueryRef<'a> {
    pub instance: &'a str,
    pub expect: &'a str,
    pub at: u64,
}
impl<'a> From<&'a Query> for QueryRef<'a> {
    fn from(q: &'a Query) -> Self {
        Self {
            instance: &q.instance,
            expect: &q.expect,
            at: q.at,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeIndex {
    Admitted { index: usize },
    Open,
    Superseded { by_index: usize },
    Unknown { reason: &'static str },
}

/// Indices refer to iteration order. Only the ID chain matters, not entry
/// revisions: `at` is the observed srev of W or W/op, not a CAS.
pub fn resolve_outcome<'a, 'q>(
    instance: &str,
    head: Option<HeadRef<'_>>,
    log: impl IntoIterator<Item = EntryRef<'a>>,
    id: &str,
    query: impl Into<QueryRef<'q>>,
) -> OutcomeIndex {
    use OutcomeIndex::*;
    let q = query.into();
    if q.instance != instance {
        return Unknown {
            reason: "restarted",
        };
    }
    let Some(head) = head.filter(|t| t.held_since <= q.at) else {
        return Unknown { reason: "released" };
    };
    let mut successor = None;
    for (index, entry) in log.into_iter().enumerate() {
        if entry.id == id {
            return Admitted { index };
        }
        if successor.is_none() && entry.after == Some(q.expect) {
            successor = Some(index);
        }
    }
    if head.id == q.expect {
        Open
    } else if let Some(by_index) = successor {
        Superseded { by_index }
    } else {
        Unknown { reason: "expired" }
    }
}

pub fn outcome<'a>(instance: &str, target: Option<&'a Target>, id: &str, q: &Query) -> Outcome<'a> {
    let head = target.map(|t| HeadRef {
        id: &t.head.id,
        held_since: t.held_since,
    });
    let log = target.into_iter().flat_map(|t| &t.ops).map(|r| EntryRef {
        id: &r.head.id,
        after: r.head.after.as_deref(),
    });
    match resolve_outcome(instance, head, log, id, q) {
        OutcomeIndex::Admitted { index } => Outcome::Admitted {
            record: &target.unwrap().ops[index],
        },
        OutcomeIndex::Open => Outcome::Open,
        OutcomeIndex::Superseded { .. } => Outcome::Superseded,
        OutcomeIndex::Unknown { reason } => Outcome::Unknown { reason },
    }
}
impl Targets {
    pub fn install(&mut self, path: &str, rev: u64) {
        self.release(path);
        self.targets.insert(
            path.into(),
            Target {
                held_since: rev,
                head: Head {
                    id: random_id(),
                    after: None,
                    kind: "init".into(),
                    status: Status::Completed,
                },
                ops: VecDeque::new(),
            },
        );
    }
    pub fn release(&mut self, path: &str) {
        self.occupied.remove(path);
        self.targets.remove(path);
    }
    pub fn get(&self, path: &str) -> Option<&Target> {
        self.targets.get(path)
    }
    pub fn token(&self, path: &str) -> Option<&AdmissionToken> {
        self.occupied.get(path)
    }
    pub fn admit(
        &mut self,
        path: &str,
        w: &Write,
        rev: u64,
    ) -> Result<Option<AdmissionToken>, Error> {
        self.admit_with(path, w, rev, || Ok(AdmissionPlan::default()), || Ok(()))
    }
    /// The caller holds its projection lock throughout planning, validation and publication.
    /// Returns None for a repeat: do not schedule another worker.
    pub fn admit_with(
        &mut self,
        path: &str,
        w: &Write,
        rev: u64,
        plan: impl FnOnce() -> Result<AdmissionPlan, Error>,
        validate: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Option<AdmissionToken>, Error> {
        if !valid_id(&w.id) || !valid_id(&w.expect) || w.kind.is_empty() {
            return Err(Error::Invalid);
        }
        let primary = self.get(path).ok_or(Error::Missing)?;
        if primary.head.id == w.id {
            return Ok(None);
        }
        if primary.head.id != w.expect {
            return Err(Error::Stale);
        }
        if self.token(path).is_some() {
            return Err(Error::NotAllowed);
        }
        let mut plan = plan()?;
        plan.records.insert(path.into());
        for p in &plan.records {
            plan.locks.entry(p.clone()).or_default();
        }
        for (p, expect) in &plan.locks {
            let t = self.get(p).ok_or(Error::Missing)?;
            if expect.as_ref().is_some_and(|id| *id != t.head.id) {
                return Err(Error::Stale);
            }
            if self.token(p).is_some()
                || t.head.status == Status::Running
                || plan.records.contains(p)
                    && (t.head.id == w.id
                        || t.ops
                            .iter()
                            .any(|r| r.head.id == w.id || r.head.after.as_ref() == Some(&w.id)))
            {
                return Err(Error::NotAllowed);
            }
        }
        validate()?;
        let token = AdmissionToken(Arc::new(plan));
        for p in token.0.locks.keys() {
            self.occupied.insert(p.clone(), token.clone());
        }
        for p in &token.0.records {
            let t = self.targets.get_mut(p).unwrap();
            t.head = Head {
                id: w.id.clone(),
                after: Some(t.head.id.clone()),
                kind: w.kind.clone(),
                status: Status::Running,
            };
            if t.ops.len() == K {
                t.ops.pop_front();
            }
            t.ops.push_back(Record {
                head: t.head.clone(),
                rev,
            });
        }
        Ok(Some(token))
    }
    pub fn finish(&mut self, token: &AdmissionToken, status: Status) {
        assert_ne!(status, Status::Running);
        for p in token.0.locks.keys() {
            if self.token(p) != Some(token) {
                continue;
            }
            self.occupied.remove(p);
            if !token.0.records.contains(p) {
                continue;
            }
            let t = self.targets.get_mut(p).unwrap();
            t.head.status = status;
            t.ops.back_mut().unwrap().head.status = status;
        }
    }
}
