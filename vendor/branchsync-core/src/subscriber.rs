use crate::{wire::*, *};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Instant;

/// A negotiated selection. Discard have/hash from foreign instances before use.
#[derive(Default, Clone)]
pub struct Selection {
    pub path: String,
    pub have: Option<u64>,
    pub hash: Option<String>,
    pub window: Option<usize>,
}

impl Selection {
    pub fn snapshot(&self, node: &Node) -> Snapshot {
        let have = self.have.filter(|&at| {
            at != node.srev || self.hash.as_ref().is_none_or(|h| *h == short(&node.hash))
        });
        node.snapshot(have, self.window)
    }
}

pub enum Update {
    Changes(Vec<Change>),
    Check(Vec<Check>),
}
impl Update {
    pub fn body(&self) -> Body<'_> {
        match self {
            Self::Changes(changes) => Body::Changes(changes),
            Self::Check(checks) => Body::Check(checks),
        }
    }
}
pub struct Delivery {
    pub first: bool,
    pub rev: u64,
    pub update: Update,
}

/// One instance, one ordered writer. The latest tree is the queued frontier;
/// `written` advances only when the transport takes a delivery.
pub struct Subscriber {
    paths: Vec<Selection>,
    tree: Arc<Tree>,
    written: BTreeMap<String, u64>,
    finished: BTreeSet<String>,
    first: bool,
    pacer: Pacer,
    queue: VecDeque<(Delivery, usize)>,
    bytes: usize,
    budget: usize,
}

impl Subscriber {
    pub fn new(tree: Arc<Tree>, paths: Vec<Selection>, pacer: Pacer, budget: usize) -> Self {
        let mut sub = Self {
            paths,
            tree,
            pacer,
            budget,
            first: true,
            written: BTreeMap::new(),
            finished: BTreeSet::new(),
            queue: VecDeque::new(),
            bytes: 0,
        };
        sub.coalesce();
        sub
    }
    pub fn tree(&self) -> &Tree {
        &self.tree
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.pacer.deadline()
    }
    pub fn queued_bytes(&self) -> usize {
        self.bytes
    }
    pub fn publish(&mut self, tree: Arc<Tree>, now: Instant) {
        self.publish_ended(tree, now, &BTreeMap::new());
    }
    /// Explicit ends also cover a path that never appeared (e.g. a load failure).
    pub fn publish_ended(&mut self, tree: Arc<Tree>, now: Instant, ends: &BTreeMap<String, End>) {
        assert_eq!(tree.instance, self.tree.instance);
        assert!(tree.rev >= self.tree.rev);
        let mut changes = Vec::new();
        for s in &self.paths {
            let path = &s.path;
            if self.finished.contains(path) {
                continue;
            }
            let old = self.tree.get(path);
            let current = tree.get(path);
            if let Some(end) = ends.get(path).copied().or_else(|| {
                (old.is_some() && current.is_none()).then_some(End {
                    reason: "deleted",
                    r#final: false,
                })
            }) {
                if end.r#final {
                    self.finished.insert(path.clone());
                }
                self.pacer.settled(path);
                changes.push(Change::End {
                    path: path.clone(),
                    end,
                });
                continue;
            }
            let Some(node) = current else { continue };
            if let Some(prev) = old {
                if node.srev == prev.srev {
                    continue;
                }
                if self.tree.rev + 1 == tree.rev {
                    self.pacer.changed(path, now);
                    changes.push(Change::Delta {
                        path: path.clone(),
                        from: prev.srev,
                        ops: node.changes_from(prev, s.window),
                    });
                    continue;
                }
            }
            self.pacer.settled(path);
            changes.push(Change::Snapshot {
                path: path.clone(),
                snapshot: node.snapshot(old.map(|o| o.srev), s.window),
            });
        }
        self.tree = tree;
        if !changes.is_empty() {
            self.push(Update::Changes(changes));
        }
    }
    pub fn checkpoints(&mut self, now: Instant) {
        let checks: Vec<_> = self
            .pacer
            .due(now)
            .into_iter()
            .filter_map(|path| {
                let node = self.tree.get(&path)?;
                Some(Check {
                    path,
                    at: node.srev,
                    hash: short(&node.hash),
                })
            })
            .collect();
        if !checks.is_empty() {
            self.push(Update::Check(checks));
        }
    }
    fn push(&mut self, update: Update) {
        let rev = self.tree.rev;
        // Count the JSON envelope without allocating an encoded copy.
        let bytes = bounded(
            &Event {
                hello: None,
                rev,
                body: update.body(),
            },
            0,
            false,
        )
        .unwrap_err();
        self.bytes += bytes;
        self.queue.push_back((
            Delivery {
                first: false,
                rev,
                update,
            },
            bytes,
        ));
        if self.bytes > self.budget {
            self.coalesce();
        }
    }
    /// Replace the backlog with one recovery cut. This single cut is exempt
    /// from the queue budget; the transport still enforces its frame limit.
    pub fn coalesce(&mut self) {
        let mut ends = BTreeMap::new();
        for (event, _) in self.queue.drain(..) {
            if let Update::Changes(changes) = event.update {
                for change in changes {
                    match change {
                        Change::End { path, end } => {
                            ends.insert(path, end);
                        }
                        Change::Snapshot { path, .. } | Change::Delta { path, .. } => {
                            ends.remove(&path);
                        }
                    }
                }
            }
        }
        self.bytes = 0;
        let mut changes = Vec::new();
        for s in &self.paths {
            let path = s.path.clone();
            self.pacer.settled(&path);
            if let Some(end) = ends.remove(&path) {
                changes.push(Change::End { path, end });
            } else if !self.finished.contains(&path) {
                if let Some(node) = self.tree.get(&path) {
                    let snapshot = if self.first {
                        s.snapshot(node)
                    } else {
                        node.snapshot(self.written.get(&path).copied(), s.window)
                    };
                    changes.push(Change::Snapshot { path, snapshot });
                } else if self.first || self.written.contains_key(&path) {
                    changes.push(Change::End {
                        path,
                        end: End {
                            reason: "absent",
                            r#final: false,
                        },
                    });
                }
            }
        }
        if !changes.is_empty() {
            self.queue.push_back((
                Delivery {
                    first: self.first,
                    rev: self.tree.rev,
                    update: Update::Changes(changes),
                },
                0,
            ));
        }
    }
    pub fn pop(&mut self) -> Option<Delivery> {
        let (event, bytes) = self.queue.pop_front()?;
        self.bytes -= bytes;
        self.first = false;
        if let Update::Changes(changes) = &event.update {
            for change in changes {
                match change {
                    Change::End { path, .. } => {
                        self.written.remove(path);
                    }
                    Change::Snapshot { path, snapshot } => {
                        self.written.insert(path.clone(), snapshot.at);
                    }
                    Change::Delta { path, .. } => {
                        self.written.insert(path.clone(), event.rev);
                    }
                }
            }
        }
        Some(event)
    }
}
