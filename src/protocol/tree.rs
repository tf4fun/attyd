//! The state tree of protocol revision 4 (docs/protocol.md, §4.7).
//!
//! The bridge's published state is one tree of nodes. A commit hands `Tree::commit` the
//! complete tree the bridge now publishes, as a `Spec`; the tree compares it with what it
//! holds, gives every node whose value changed the new revision and leaves the others
//! alone. Nothing changed: no new revision. So a node's `rev` is the revision at which the
//! value at its path last changed, and its `srev` is the largest `rev` in its subtree:
//! if `srev(N) ≤ r`, the value at `N`'s path is the same now as at `r` (§4.7).
//!
//! Values are compared by `Arc` first, so an entry the bridge did not touch costs a
//! pointer comparison, not a walk of its JSON.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use branchsync_core::{DomainShape, Kind, Node as CoreNode, Spec as CoreSpec};
use serde_json::{Map, Value};

use super::diff::{self, Text};
use super::hash::{self, Hash, TextRule};
use super::{AppendTail, Op};

/// What a node holds (§4.2).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Spec {
    /// Identity is a proof that the whole subtree is unchanged.
    Shared(Arc<Spec>),
    /// A nonempty history, whose final entry can stream independently.
    History(Arc<[Spec]>, Box<Spec>),
    /// Any JSON, with the text positions it hashes through chains; it has no child nodes.
    Value(Arc<Value>, TextRule),
    /// Its own fields, and named child nodes.
    Object { fields: Map<String, Value>, children: BTreeMap<String, Spec> },
    /// The set of keys, and one node per key.
    Map(BTreeMap<String, Spec>),
    /// The child as it is now (an empty map if there is none): for a part of the tree another
    /// step of the same commit derives, such as the views.
    Keep,
    /// The length, and one node per index.
    List(Vec<Spec>),
}

impl Spec {
    pub(crate) fn value(value: Value) -> Self {
        Self::Value(Arc::new(value), TextRule::None)
    }

    /// A value whose text positions `rule` names (design §4.6).
    pub(crate) fn text_value(value: Arc<Value>, rule: TextRule) -> Self {
        Self::Value(value, rule)
    }

    pub(crate) fn object(
        fields: Map<String, Value>,
        children: impl IntoIterator<Item = (impl Into<String>, Spec)>,
    ) -> Self {
        Self::Object { fields, children: children.into_iter().map(|(k, v)| (k.into(), v)).collect() }
    }

    pub(crate) fn map(children: impl IntoIterator<Item = (impl Into<String>, Spec)>) -> Self {
        Self::Map(children.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }
}

pub(crate) const SCHEMA: &str = "attyd-bs-v1";

/// Core asks for node boundaries separately from the projection. Record the domain
/// declarations while lowering the spec, including arbitrary escaped map keys.
#[derive(Default)]
struct Shape(HashMap<String, (Kind, TextRule)>);

impl DomainShape for Shape {
    fn id(&self) -> &str {
        SCHEMA
    }
    fn kind(&self, path: &str) -> Option<Kind> {
        Some(self.0.get(path)?.0)
    }
    fn text_positions(&self, path: &str, own: &Value) -> Vec<String> {
        hash::text_pointers(self.0[path].1, own)
    }
}

impl Shape {
    fn lower(&mut self, path: &str, spec: &Spec, old: Option<&Node>) -> CoreSpec {
        let (kind, rule, projection) = match spec {
            Spec::Shared(shared) => {
                if old
                    .and_then(|n| n.index.shared.as_ref())
                    .is_some_and(|s| Arc::ptr_eq(s, shared))
                {
                    return CoreSpec::Keep;
                }
                return self.lower(path, shared, old);
            }
            Spec::History(prefix, last) => {
                let old = old.filter(|n| n.inner.kind() == Kind::List);
                let key = prefix.len().to_string();
                let tail = self.lower(
                    &diff::child(path, &key),
                    last,
                    old.and_then(|n| n.child(&key)),
                );
                if old.is_some_and(|n| n.has_prefix(prefix)) {
                    return CoreSpec::Last(Box::new(tail));
                }
                let items = prefix
                    .iter()
                    .enumerate()
                    .map(|(i, item)| self.lower(&diff::child(path, &i.to_string()), item, None))
                    .chain([tail])
                    .collect();
                (Kind::List, TextRule::None, CoreSpec::List(items))
            }
            Spec::Value(value, _)
                if old.is_some_and(|n| {
                    n.inner.kind() == Kind::Value && Arc::ptr_eq(n.inner.own(), value)
                }) =>
            {
                return CoreSpec::Keep;
            }
            Spec::Value(value, rule) => (Kind::Value, *rule, CoreSpec::Value(value.clone())),
            Spec::List(items) => (
                Kind::List,
                TextRule::None,
                CoreSpec::List(
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| self.lower(&diff::child(path, &i.to_string()), item, None))
                        .collect(),
                ),
            ),
            Spec::Object { children, .. } | Spec::Map(children) => {
                let kind = if matches!(spec, Spec::Map(_)) { Kind::Map } else { Kind::Object };
                let old = old.filter(|n| n.inner.kind() == kind);
                let children = children
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            self.lower(&diff::child(path, k), v, old.and_then(|n| n.child(k))),
                        )
                    })
                    .collect();
                match spec {
                    Spec::Object { fields, .. } => {
                        (Kind::Object, TextRule::None, CoreSpec::Object { fields: fields.clone(), children })
                    }
                    _ => (Kind::Map, TextRule::None, CoreSpec::Map(children)),
                }
            }
            Spec::Keep => unreachable!(),
        };
        self.0.insert(path.into(), (kind, rule));
        projection
    }
}

/// The bridge exposes lists as slices and keeps the append boundary for derived output
/// views. The immutable core node owns all values, versions, hashes and chains.
#[derive(Clone)]
pub(crate) struct Node {
    inner: Arc<CoreNode>,
    index: Arc<Index>,
    // The regression suite observes which shared nodes have served a hash.
    #[cfg(test)]
    hash: OnceLock<Hash>,
}

#[derive(Default)]
struct Index {
    shared: Option<Arc<Spec>>,
    history: Option<Box<HistoryIndex>>,
    named: BTreeMap<String, Node>,
    items: Vec<Node>,
    rule: Option<TextRule>,
    text: TextHistory,
}

struct HistoryIndex {
    prefix: Arc<[Spec]>,
    nodes: Arc<[Node]>,
    last: Node,
    complete: OnceLock<Vec<Node>>,
}

#[derive(Default)]
pub(crate) struct TextHistory {
    pub positions: BTreeMap<String, PositionHistory>,
}

#[derive(Clone)]
pub(crate) struct PositionHistory {
    pub replaced: u64,
    #[cfg(test)]
    pub segments: Arc<Vec<u64>>,
}

impl Node {
    fn has_prefix(&self, prefix: &Arc<[Spec]>) -> bool {
        self.index
            .history
            .as_ref()
            .is_some_and(|h| Arc::ptr_eq(&h.prefix, prefix))
    }

    fn bind(inner: &Arc<CoreNode>, spec: &Spec, old: Option<&Self>) -> Self {
        if let Some(old) = old.filter(|o| Arc::ptr_eq(&o.inner, inner)) {
            return old.clone();
        }
        let child =
            |k: &str, spec| Self::bind(inner.child(k).unwrap(), spec, old.and_then(|n| n.child(k)));
        let mut index = Index::default();
        let spec = if let Spec::Shared(shared) = spec {
            index.shared = Some(shared.clone());
            shared.as_ref()
        } else {
            spec
        };
        match spec {
            Spec::Shared(_) => unreachable!("nested shared wrapper"),
            Spec::History(prefix, last) => {
                let nodes = if let Some(previous) = old.filter(|n| n.has_prefix(prefix)) {
                    previous.index.history.as_ref().unwrap().nodes.clone()
                } else {
                    prefix
                        .iter()
                        .enumerate()
                        .map(|(i, v)| child(&i.to_string(), v))
                        .collect()
                };
                index.history = Some(Box::new(HistoryIndex {
                    prefix: prefix.clone(),
                    nodes,
                    last: child(&prefix.len().to_string(), last),
                    complete: OnceLock::new(),
                }));
            }
            Spec::Object { children, .. } | Spec::Map(children) => {
                index.named = children.iter().map(|(k, v)| (k.clone(), child(k, v))).collect();
            }
            Spec::List(items) => {
                index.items = items.iter().enumerate().map(|(i, v)| child(&i.to_string(), v)).collect();
            }
            Spec::Value(value, rule) => {
                index.rule = Some(*rule);
                for p in hash::text_pointers(*rule, value) {
                    let text = value.pointer(&p).unwrap().as_str().unwrap();
                    let previous = old.and_then(|o| {
                        let before = o.inner.own().pointer(&p)?.as_str()?;
                        o.text_history().positions.get(&p).filter(|_| text.starts_with(before))
                    });
                    let position = PositionHistory {
                        replaced: previous.map_or(inner.rev, |pos| pos.replaced),
                        #[cfg(test)]
                        segments: Arc::new(
                            (0..inner.text_chain(&p).unwrap().segment_count())
                                .map(|i| {
                                    let end = inner.text_chain(&p).unwrap().segment(i).unwrap().1;
                                    previous
                                        .filter(|_| old.unwrap().inner.text_chain(&p).unwrap().len() >= end)
                                        .map_or(inner.rev, |pos| pos.segments[i])
                                })
                                .collect(),
                        ),
                    };
                    index.text.positions.insert(p, position);
                }
            }
            Spec::Keep => unreachable!(),
        }
        Self {
            inner: inner.clone(),
            index: Arc::new(index),
            #[cfg(test)]
            hash: OnceLock::new(),
        }
    }

    pub(crate) fn rev(&self) -> u64 {
        self.inner.rev
    }
    pub(crate) fn srev(&self) -> u64 {
        self.inner.srev
    }
    pub(crate) fn field(&self, name: &str) -> Option<&Value> {
        (self.inner.kind() == Kind::Object).then(|| self.inner.own().get(name)).flatten()
    }
    pub(crate) fn items(&self) -> &[Node] {
        if let Some(history) = &self.index.history {
            return history.complete.get_or_init(|| {
                history
                    .nodes
                    .iter()
                    .chain([&history.last])
                    .cloned()
                    .collect()
            });
        }
        &self.index.items
    }
    pub(crate) fn child_names(&self) -> Vec<&str> {
        self.index.named.keys().map(String::as_str).collect()
    }
    pub(crate) fn child(&self, key: &str) -> Option<&Node> {
        if self.inner.kind() == Kind::List {
            self.inner.child(key)?;
            let i = key.parse::<usize>().ok()?;
            if let Some(history) = &self.index.history {
                return Some(history.nodes.get(i).unwrap_or(&history.last));
            }
            self.index.items.get(i)
        } else {
            self.index.named.get(key)
        }
    }
    pub(crate) fn value_arc(&self) -> Option<Arc<Value>> {
        (self.inner.kind() == Kind::Value).then(|| self.inner.own().clone())
    }
    pub(crate) fn as_value(&self) -> Option<(&Value, TextRule)> {
        Some((self.inner.own(), self.index.rule?))
    }
    pub(crate) fn text_history(&self) -> &TextHistory {
        &self.index.text
    }
    pub(crate) fn text_chain(&self, pointer: &str) -> Option<&hash::TextChain> {
        self.inner.text_chain(pointer)
    }
    pub(crate) fn hash(&self) -> Hash {
        #[cfg(test)]
        self.hash.get_or_init(|| self.inner.hash);
        self.inner.hash
    }
    pub(crate) fn document(&self, window: Option<usize>) -> Value {
        self.inner.document(window)
    }
    #[cfg(test)]
    pub(crate) fn to_value(&self) -> Value {
        self.document(None)
    }
    pub(crate) fn to_value_windowed(&self, window: usize) -> Value {
        self.document(Some(window))
    }
    pub(crate) fn partial(&self, have: u64, window: Option<usize>) -> super::tree_stream::wire::SNode {
        self.inner.partial(Some(have), window).into()
    }

    #[cfg(test)]
    pub(crate) fn kind_name(&self) -> &'static str {
        match self.inner.kind() {
            Kind::Value => "value",
            Kind::Object => "object",
            Kind::Map => "map",
            Kind::List => "list",
        }
    }
    #[cfg(test)]
    pub(crate) fn walk<'a>(&'a self, path: &str, visit: &mut impl FnMut(&str, &'a Node)) {
        visit(path, self);
        for (k, node) in &self.index.named {
            node.walk(&diff::child(path, k), visit);
        }
        for (i, node) in self.items().iter().enumerate() {
            node.walk(&diff::child(path, &i.to_string()), visit);
        }
    }
}

/// Diff only changed branches. The bridge appends lists even from empty, replaces
/// shrinking lists, and applies its terminal-tail policy inside value nodes.
fn changes(path: &str, old: &CoreNode, new: &CoreNode, ops: &mut Vec<Op>) {
    if std::ptr::eq(old, new) {
        return;
    }
    if let Some(key) = new.shared_prefix(old) {
        changes(
            &diff::child(path, key),
            old.child(key).unwrap(),
            new.child(key).unwrap(),
            ops,
        );
        return;
    }
    let (before, after) = (old.children(), new.children());
    if old.kind() != new.kind() || (new.kind() == Kind::List && before.len() > after.len()) {
        ops.push(Op::Set { path: path.into(), value: new.document(None) });
        return;
    }
    if new.kind() == Kind::List {
        let mut changed: Vec<_> = before
            .iter()
            .filter(|(k, prev)| !Arc::ptr_eq(prev, &after[*k]))
            .collect();
        changed.sort_unstable_by_key(|(k, _)| k.parse::<usize>().unwrap());
        for (k, prev) in changed {
            changes(&diff::child(path, k), prev, &after[k], ops);
        }
        if after.len() > before.len() {
            let values = (before.len()..after.len()).map(|i| after[&i.to_string()].document(None)).collect();
            ops.push(Op::Append { path: path.into(), tail: AppendTail::Values { values } });
        }
        return;
    }
    if new.rev != old.rev {
        diff::diff(path, old.own(), new.own(), &text_mode, ops);
    }
    for k in before.keys().filter(|k| !after.contains_key(*k)) {
        ops.push(Op::Remove { path: diff::child(path, k) });
    }
    for (k, n) in after {
        if before.get(k).is_some_and(|prev| Arc::ptr_eq(prev, n)) {
            continue;
        }
        let path = diff::child(path, k);
        match before.get(k) {
            Some(o) => changes(&path, o, n, ops),
            None => ops.push(Op::Set { path, value: n.document(None) }),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Tree {
    pub(super) core: branchsync_core::Tree,
    root: Node,
    spec: Arc<BTreeMap<String, Spec>>,
}

impl Tree {
    pub(crate) fn new(instance: impl Into<String>) -> Self {
        let spec = Spec::Map(BTreeMap::new());
        let mut shape = Shape::default();
        let empty = shape.lower("", &spec, None);
        let mut core = branchsync_core::Tree::from_spec(shape, &empty);
        core.instance = instance.into();
        core.rev = 0;
        let root = Node::bind(&core.root, &spec, None);
        Self { core, root, spec: Default::default() }
    }
    pub(crate) fn instance(&self) -> &str {
        &self.core.instance
    }
    pub(crate) fn rev(&self) -> u64 {
        self.core.rev
    }
    pub(crate) fn root(&self) -> &Node {
        &self.root
    }
    pub(crate) fn get(&self, path: &str) -> Option<&Node> {
        branchsync_core::tokens(path)?.iter().try_fold(&self.root, |node, key| node.child(key))
    }

    #[cfg(test)]
    pub(crate) fn commit(&mut self, root: BTreeMap<String, Spec>) -> Option<u64> {
        self.commit_with_ops(root).map(|committed| committed.rev)
    }
    #[cfg(test)]
    pub(crate) fn commit_with_ops(&mut self, root: BTreeMap<String, Spec>) -> Option<Committed> {
        let next = self.stage(root)?;
        self.publish(next)
    }

    fn stage(&self, mut root: BTreeMap<String, Spec>) -> Option<Self> {
        if self.rev() == 0 && root.is_empty() {
            return None;
        }
        for (key, spec) in &mut root {
            if matches!(spec, Spec::Keep) {
                *spec = self.spec.get(key).cloned().unwrap_or_else(|| Spec::Map(BTreeMap::new()));
            }
        }
        let spec = Spec::Map(root);
        let mut shape = Shape::default();
        let projection = shape.lower("", &spec, Some(&self.root));
        let mut core = self.core.clone();
        core.shape = Arc::new(shape);
        if !core.commit_spec(&projection) {
            return None;
        }
        let root = Node::bind(&core.root, &spec, Some(&self.root));
        let Spec::Map(spec) = spec else { unreachable!() };
        Some(Self { core, root, spec: Arc::new(spec) })
    }

    fn publish(&mut self, next: Self) -> Option<Committed> {
        let mut ops = Vec::new();
        changes("", &self.core.root, &next.core.root, &mut ops);
        *self = next;
        Some(Committed { rev: self.rev(), ops })
    }

    pub(crate) fn commit_with_views(
        &mut self,
        mut root: BTreeMap<String, Spec>,
        derive: impl FnOnce(&Tree) -> Spec,
    ) -> Option<Committed> {
        root.insert(VIEWS.into(), Spec::Keep);
        let Some(mut candidate) = self.stage(root) else { return self.commit_views(derive) };
        let views = derive(&candidate);
        if candidate.spec.get(VIEWS) != Some(&views) {
            // Reuse the staged nodes, but publish canonical state and views atomically.
            let mut root = Arc::unwrap_or_clone(std::mem::take(&mut candidate.spec));
            root.insert(VIEWS.into(), views);
            candidate.core.rev = self.rev();
            candidate = candidate.stage(root)?;
        }
        self.publish(candidate)
    }

    pub(crate) fn commit_views(&mut self, derive: impl FnOnce(&Tree) -> Spec) -> Option<Committed> {
        let views = derive(self);
        if self.spec.get(VIEWS) == Some(&views) {
            return None;
        }
        self.commit_at("/views", views)
    }

    pub(crate) fn commit_at(&mut self, path: &str, spec: Spec) -> Option<Committed> {
        let tokens = branchsync_core::tokens(path)?;
        let (key, parents) = tokens.split_last()?;
        let mut root = (*self.spec).clone();
        let mut children = &mut root;
        for token in parents {
            children = match children.get_mut(token)? {
                Spec::Object { children, .. } | Spec::Map(children) => children,
                _ => return None,
            };
        }
        children.insert(key.clone(), spec);
        let next = self.stage(root)?;
        self.publish(next)
    }
}

/// The top-level key of the derived views (design §4.5).
pub(crate) const VIEWS: &str = "views";

/// What a commit changed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Committed {
    pub rev: u64,
    /// JSON Pointer ops from the root; they turn `to_value()` of the tree before into that of
    /// the tree after.
    pub ops: Vec<Op>,
}

/// Terminal output is a bounded tail; every other string grows or is set.
fn text_mode(path: &str) -> Text {
    if path.contains("/terminals/") && path.ends_with("/output") { Text::Tail } else { Text::Grow }
}

/// A JSON Pointer token for `key` (RFC 6901).
pub(crate) fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// The key a JSON Pointer token stands for.
pub(crate) fn unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

#[cfg(test)]
mod tests;
