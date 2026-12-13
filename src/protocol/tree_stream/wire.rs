//! BranchSync v1 framing. Keep envelopes typed: converting through Value can reorder fields.
use super::params::StreamQuery;
use branchsync_core::wire::{self, Hello, Limits, bounded};
#[cfg(test)]
use std::collections::BTreeMap;

#[cfg(test)]
use serde::Deserialize;
use serde::Serialize;
#[cfg(test)]
use serde_json::Value;

use super::super::Op;
use super::super::tree_doc::ErrorSummary;

#[cfg(test)]
thread_local! {
    pub(crate) static ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One event: the first of a stream names its `instance`; a commit or a catch-up carries
/// `changes`; a checkpoint carries `check`.
#[cfg_attr(test, derive(Debug, Clone, PartialEq, Deserialize))]
#[derive(Serialize)]
pub(crate) struct Event {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    pub rev: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<Change>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<Vec<Check>>,
}

impl Event {
    /// The domain extends End with a bounded error summary. Serialize changes by
    /// reference, using the same writer for SSE and polling.
    pub(crate) fn frame(&self, limits: &Limits) -> (Vec<u8>, Option<usize>) {
        #[derive(Serialize)]
        struct Frame<'a> {
            #[serde(flatten)]
            hello: Option<Hello<'a>>,
            rev: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            changes: Option<&'a [Change]>,
            #[serde(skip_serializing_if = "Option::is_none")]
            check: Option<&'a [Check]>,
        }
        let hello = || {
            self.instance.as_deref().map(|instance| Hello {
                protocol: "branchsync/1",
                schema: super::super::tree::SCHEMA,
                instance,
                limits,
            })
        };
        let frame = Frame {
            hello: hello(),
            rev: self.rev,
            changes: self.changes.as_deref(),
            check: self.check.as_deref(),
        };
        #[cfg(test)]
        ENCODINGS.with(|count| count.set(count.get() + 1));
        match bounded(&frame, limits.max_event, true) {
            Ok(bytes) => (bytes, None),
            Err(bytes) => {
                // The entire cut is rejected, including any paths that would have fit.
                let marker = wire::Event {
                    hello: hello(),
                    rev: self.rev,
                    body: wire::Body::Overflow {
                        bytes,
                        paths: None,
                        all: Some(true),
                    },
                };
                (
                    bounded(&marker, limits.max_event, true).expect("fixed hello fits 512 bytes"),
                    Some(bytes),
                )
            }
        }
    }

    pub(crate) fn read(self, query: &StreamQuery, single: bool) -> Result<Vec<u8>, usize> {
        #[derive(Serialize)]
        struct Read {
            instance: String,
            rev: u64,
            #[serde(flatten)]
            body: Body,
        }
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Body {
            Batch { results: Vec<Item> },
            Single { change: Change },
            Same(Item),
        }
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Item {
            Change(Change),
            Same {
                #[serde(skip_serializing_if = "Option::is_none")]
                path: Option<String>,
                at: u64,
                hash: String,
                unchanged: bool,
            },
        }
        let instance = self.instance.expect("initial read cut");
        let mut results = self
            .changes
            .expect("initial changes")
            .into_iter()
            .map(|change| {
                if let Change::Snapshot { path, snapshot } = &change
                    && matches!(snapshot.node, SNode::Same { .. })
                {
                    return Item::Same {
                        path: (!single).then(|| path.clone()),
                        at: snapshot.at,
                        hash: snapshot.hash.clone(),
                        unchanged: true,
                    };
                }
                Item::Change(change)
            });
        let body = if single {
            match results.next().expect("single selection") {
                Item::Change(change) => Body::Single { change },
                same => Body::Same(same),
            }
        } else {
            Body::Batch {
                results: results.collect(),
            }
        };
        bounded(
            &Read {
                instance,
                rev: self.rev,
                body,
            },
            query.max_response.unwrap_or(usize::MAX),
            false,
        )
    }
}

#[cfg_attr(test, derive(Debug, Clone, PartialEq, Deserialize))]
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Change {
    Snapshot {
        path: String,
        snapshot: Snapshot,
    },
    /// Ops relative to `path`, applied when the client holds `from`.
    Ops {
        path: String,
        from: u64,
        ops: Vec<Op>,
    },
    End {
        path: String,
        end: End,
    },
}

impl Change {
    pub(crate) fn path(&self) -> &str {
        match self {
            Self::Snapshot { path, .. } | Self::Ops { path, .. } | Self::End { path, .. } => path,
        }
    }
}

#[cfg_attr(test, derive(Debug, Clone, PartialEq, Deserialize))]
#[derive(Serialize)]
pub(crate) struct Check {
    pub path: String,
    pub at: u64,
    pub hash: String,
}

#[cfg_attr(test, derive(Deserialize))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct End {
    pub reason: EndReason,
    pub r#final: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub error: Option<ErrorSummary>,
}

#[cfg_attr(test, derive(Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) enum EndReason {
    Deleted,
    Closed,
    LoadFailed,
    Absent,
    Replaced,
}

#[cfg_attr(test, derive(Debug, Clone, PartialEq, Deserialize))]
#[derive(Serialize)]
pub(crate) struct Snapshot {
    /// The `have` it builds on; `null` replaces everything.
    pub base: Option<u64>,
    /// The path version after installing it.
    pub at: u64,
    pub hash: String,
    pub node: SNode,
}

#[cfg(not(test))]
pub(crate) use branchsync_core::wire::SNode;

/// The test replica also needs to deserialize and compare nodes.
#[cfg(test)]
#[cfg_attr(test, derive(Deserialize))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum SNode {
    /// The whole subtree as JSON.
    Value { v: Value },
    /// An object: its own fields, the names of all its children and those that changed.
    Object {
        o: Value,
        k: Vec<String>,
        c: BTreeMap<String, SNode>,
    },
    /// A map: all its keys and the children that changed.
    Map {
        m: Vec<String>,
        c: BTreeMap<String, SNode>,
    },
    /// A list: its length and the items that changed, by index.
    List {
        l: usize,
        c: BTreeMap<String, SNode>,
    },
    /// The followed path is as the client holds it.
    Same { same: bool },
}
