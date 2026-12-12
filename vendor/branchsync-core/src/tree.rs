use crate::{wire::*, *};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Value,
    Object,
    Map,
    List,
}
pub trait DomainShape: Send + Sync + 'static {
    fn id(&self) -> &str;
    fn kind(&self, path: &str) -> Option<Kind>;
    fn text_positions(&self, _path: &str, _own: &Value) -> Vec<String> {
        vec![]
    }
}

/// Explicit domain boundaries. Value leaves are shared, even for nested JSON.
#[derive(Clone, Debug)]
pub enum Spec {
    /// attyd: reuse the node at this path from the staged tree.
    Keep,
    /// attyd: same length and prefix as the staged list.
    Last(Box<Spec>),
    Value(Arc<Value>),
    Object {
        fields: Map<String, Value>,
        children: BTreeMap<String, Spec>,
    },
    Map(BTreeMap<String, Spec>),
    List(Vec<Spec>),
}

#[derive(Clone)]
pub struct Tree {
    pub instance: String,
    pub rev: u64,
    pub root: Arc<Node>,
    pub shape: Arc<dyn DomainShape>,
}
pub struct Node {
    pub rev: u64,
    pub srev: u64,
    pub hash: Hash,
    kind: Kind,
    own: Arc<Value>,
    children: std::sync::OnceLock<BTreeMap<String, Arc<Node>>>,
    streaming: Option<Box<Streaming>>,
    texts: BTreeMap<String, Arc<Text>>,
}
// attyd: split on the first tail edit. Neither the previous tail nor any
// previous revision is retained. Only a full traversal needs a joined map.
struct Prefix {
    nodes: BTreeMap<String, Arc<Node>>,
    digest: Sha256,
}
struct Streaming {
    prefix: Arc<Prefix>,
    key: String,
    last: Arc<Node>,
}
struct Text {
    chain: TextChain,
    // One stamp per current segment, without retaining historical text.
    stamps: Vec<u64>,
}

impl Text {
    fn build(text: &str, old: Option<(&str, &Arc<Self>)>, now: u64) -> Arc<Self> {
        let mut chain = TextChain::default();
        let mut stamps = vec![];
        if let Some((previous, cached)) = old {
            let common = cached.chain.common_segments(previous, text);
            if common == cached.chain.segment_count() {
                if previous.len() == text.len() {
                    return cached.clone();
                }
                // Only pure appends preserve segment freshness.
                stamps.clone_from(&cached.stamps);
            }
            if common > 0 {
                chain = cached.chain.clone();
                chain.truncate(common);
            }
        }
        let length = chain.len();
        chain.extend(text);
        // A short final segment may stay complete if the next scalar won't fit.
        if let Some(last) = stamps.len().checked_sub(1)
            && chain.segment(last).unwrap().1 != length
        {
            stamps.pop();
        }
        stamps.resize(chain.segment_count(), now);
        Arc::new(Self { chain, stamps })
    }
}

impl Tree {
    pub fn from_spec(shape: impl DomainShape, spec: &Spec) -> Self {
        Self {
            instance: random_id(),
            rev: 1,
            root: Node::build_spec(&shape, "", spec, None, 1),
            shape: Arc::new(shape),
        }
    }
    /// Publish only on change. Clones of the tree retain their prior root.
    pub fn commit_spec(&mut self, spec: &Spec) -> bool {
        let rev = self.rev + 1;
        assert!(rev <= MAX_REV);
        let root = Node::build_spec(self.shape.as_ref(), "", spec, Some(&self.root), rev);
        if root.srev != rev {
            return false;
        }
        self.rev = rev;
        self.root = root;
        true
    }
    pub fn new(shape: impl DomainShape, doc: Value) -> Self {
        Self {
            instance: random_id(),
            rev: 1,
            root: Node::build(&shape, "", doc, None, 1),
            shape: Arc::new(shape),
        }
    }
    /// Build an immutable commit; unchanged projections do not publish.
    pub fn commit(&self, doc: Value) -> Option<Self> {
        let rev = self.rev + 1;
        assert!(rev <= MAX_REV);
        let root = Node::build(self.shape.as_ref(), "", doc, Some(&self.root), rev);
        (root.srev == rev).then(|| Self {
            instance: self.instance.clone(),
            rev,
            root,
            shape: self.shape.clone(),
        })
    }
    pub fn get(&self, path: &str) -> Option<&Node> {
        tokens(path)?
            .iter()
            .try_fold(&self.root, |node, k| node.child(k))
            .map(Arc::as_ref)
    }
    pub fn segment(
        &self,
        path: &str,
        index: usize,
        instance: &str,
        at: u64,
    ) -> Result<Segment, SegmentError> {
        self.read_segment(path, index, instance, at)
    }
    pub fn read_segment(
        &self,
        path: &str,
        index: usize,
        instance: &str,
        at: u64,
    ) -> Result<Segment, SegmentError> {
        use SegmentError::*;
        if instance != self.instance {
            return Err(Stale);
        }
        if at > self.rev {
            return Err(Future);
        }
        let mut node = &self.root;
        let mut ptr = String::new();
        for k in tokens(path).ok_or(NotFound)? {
            if ptr.is_empty()
                && let Some(next) = node.child(&k)
            {
                node = next
            } else {
                ptr = child(&ptr, &k)
            }
        }
        let cached = node.texts.get(&ptr).ok_or(NotFound)?;
        if *cached.stamps.get(index).ok_or(NotFound)? > at {
            return Err(Stale);
        }
        let text = node.own.pointer(&ptr).unwrap().as_str().unwrap();
        let (start, end, before) = cached.chain.segment(index).unwrap();
        Ok(Segment {
            before: B64.encode(before),
            segment: text[start..end].into(),
        })
    }
}

#[derive(Serialize, Debug)]
pub struct Segment {
    pub before: String,
    pub segment: String,
}
#[derive(Debug, PartialEq)]
pub enum SegmentError {
    Stale,
    Future,
    NotFound,
}

impl Node {
    pub fn kind(&self) -> Kind {
        self.kind
    }
    pub fn own(&self) -> &Arc<Value> {
        &self.own
    }
    pub fn children(&self) -> &BTreeMap<String, Arc<Node>> {
        self.children.get_or_init(|| {
            let stream = self.streaming.as_ref().unwrap();
            let mut nodes = stream.prefix.nodes.clone();
            nodes.insert(stream.key.clone(), stream.last.clone());
            nodes
        })
    }
    pub fn child(&self, key: &str) -> Option<&Arc<Node>> {
        if let Some(stream) = &self.streaming {
            if key == stream.key {
                return Some(&stream.last);
            }
            return stream.prefix.nodes.get(key);
        }
        self.children().get(key)
    }
    pub fn shared_prefix<'a>(&'a self, old: &Self) -> Option<&'a str> {
        let stream = self.streaming.as_ref()?;
        Arc::ptr_eq(&stream.prefix, &old.streaming.as_ref()?.prefix).then_some(&stream.key)
    }
    pub fn text_chain(&self, pointer: &str) -> Option<&TextChain> {
        self.texts.get(pointer).map(|t| &t.chain)
    }

    fn build_spec(
        shape: &dyn DomainShape,
        path: &str,
        spec: &Spec,
        old: Option<&Arc<Node>>,
        now: u64,
    ) -> Arc<Self> {
        if matches!(spec, Spec::Keep) {
            return old.expect("retained path exists").clone();
        }
        if let Spec::Last(item) = spec {
            let list = old.expect("retained list exists");
            assert_eq!(list.kind, Kind::List);
            let key = match &list.streaming {
                Some(stream) => stream.key.clone(),
                None => (list.children().len() - 1).to_string(),
            };
            let prev = list.child(&key).unwrap();
            let last = Self::build_spec(shape, &child(path, &key), item, Some(prev), now);
            if Arc::ptr_eq(prev, &last) {
                return list.clone();
            }
            let prefix = match &list.streaming {
                Some(stream) => stream.prefix.clone(),
                None => {
                    let mut nodes = list.children().clone();
                    nodes.remove(&key);
                    let mut digest = Sha256::new();
                    digest.update(b"l");
                    digest.update((list.children().len() as u64).to_be_bytes());
                    for i in 0..nodes.len() {
                        digest.update(nodes[&i.to_string()].hash);
                    }
                    Arc::new(Prefix { nodes, digest })
                }
            };
            let mut digest = prefix.digest.clone();
            digest.update(last.hash);
            return Arc::new(Self {
                rev: list.rev,
                srev: now,
                hash: digest.finalize().into(),
                kind: Kind::List,
                own: list.own.clone(),
                children: Default::default(),
                streaming: Some(Box::new(Streaming { prefix, key, last })),
                texts: BTreeMap::new(),
            });
        }
        if let Spec::Value(value) = spec
            && let Some(node) = old.filter(|n| n.kind == Kind::Value && Arc::ptr_eq(&n.own, value))
        {
            return node.clone();
        }
        let kind = shape.kind(path).expect("undeclared domain node");
        let old = old.filter(|o| o.kind == kind);
        let mut children = BTreeMap::new();
        let mut add = |k: String, v: &Spec| {
            let prev = old.and_then(|o| o.child(&k));
            let node = Self::build_spec(shape, &child(path, &k), v, prev, now);
            children.insert(k, node);
        };
        let own =
            match (kind, spec) {
                (Kind::Value, Spec::Value(value)) => value.clone(),
                (Kind::List, Spec::List(items)) => {
                    for (i, v) in items.iter().enumerate() {
                        add(i.to_string(), v);
                    }
                    Arc::new(Value::Null)
                }
                (Kind::Map, Spec::Map(nodes))
                | (
                    Kind::Object,
                    Spec::Object {
                        children: nodes, ..
                    },
                ) => {
                    for (k, v) in nodes {
                        add(k.clone(), v);
                    }
                    if let Spec::Object { fields, .. } = spec {
                        assert!(fields.keys().all(
                            |k| !nodes.contains_key(k) && shape.kind(&child(path, k)).is_none()
                        ));
                        if let Some(n) = old.filter(|n| n.own.as_object() == Some(fields)) {
                            n.own.clone()
                        } else {
                            Arc::new(Value::Object(fields.clone()))
                        }
                    } else {
                        Arc::new(Value::Object(Map::new()))
                    }
                }
                _ => panic!("spec does not match domain at {path}"),
            };
        Self::finish(shape, path, kind, own, children, old, now)
    }
    // Compare the incoming projection in place, without reconstructing the old
    // document. Shape and text positions are deterministic for a path/value.
    fn matches(&self, doc: &Value) -> bool {
        match self.kind {
            Kind::Value => self.own.as_ref() == doc,
            Kind::List => doc.as_array().is_some_and(|items| {
                items.len() == self.children().len()
                    && self
                        .children()
                        .iter()
                        .all(|(i, n)| n.matches(&items[i.parse::<usize>().unwrap()]))
            }),
            Kind::Object | Kind::Map => doc.as_object().is_some_and(|fields| {
                let own = self.own.as_object().unwrap();
                fields.len() == own.len() + self.children().len()
                    && own.iter().all(|(k, v)| fields.get(k) == Some(v))
                    && self
                        .children()
                        .iter()
                        .all(|(k, n)| fields.get(k).is_some_and(|v| n.matches(v)))
            }),
        }
    }
    fn build(
        shape: &dyn DomainShape,
        path: &str,
        mut own: Value,
        old: Option<&Arc<Node>>,
        now: u64,
    ) -> Arc<Self> {
        if let Some(previous) = old.filter(|o| o.matches(&own)) {
            return previous.clone();
        }
        let kind = shape.kind(path).expect("undeclared domain node");
        let old = old.filter(|o| o.kind == kind);
        let mut children = BTreeMap::new();
        let mut add = |k: String, v: Value| {
            let prev = old.and_then(|o| o.child(&k));
            children.insert(
                k.clone(),
                Self::build(shape, &child(path, &k), v, prev, now),
            );
        };
        match kind {
            Kind::Value => (),
            Kind::List => {
                for (i, v) in own
                    .take()
                    .as_array_mut()
                    .expect("list")
                    .drain(..)
                    .enumerate()
                {
                    add(i.to_string(), v)
                }
            }
            Kind::Map | Kind::Object => {
                let fields = std::mem::take(own.as_object_mut().expect("object"));
                for (k, v) in fields {
                    if kind == Kind::Map || shape.kind(&child(path, &k)).is_some() {
                        add(k, v)
                    } else {
                        own[k] = v
                    }
                }
            }
        }
        Self::finish(shape, path, kind, Arc::new(own), children, old, now)
    }

    fn finish(
        shape: &dyn DomainShape,
        path: &str,
        kind: Kind,
        own: Arc<Value>,
        children: BTreeMap<String, Arc<Node>>,
        old: Option<&Arc<Node>>,
        now: u64,
    ) -> Arc<Self> {
        let same = old.filter(|o| Arc::ptr_eq(&o.own, &own) || o.own == own);
        let rev = same
            .filter(|o| o.children().keys().eq(children.keys()))
            .map_or(now, |o| o.rev);
        let srev = children.values().fold(rev, |r, n| r.max(n.srev));
        if srev != now {
            return old.unwrap().clone();
        }
        let texts = if let Some(node) = same {
            node.texts.clone()
        } else {
            shape
                .text_positions(path, &own)
                .into_iter()
                .map(|ptr| {
                    let text = own
                        .pointer(&ptr)
                        .and_then(Value::as_str)
                        .expect("declared text");
                    let previous = old
                        .and_then(|o| Some((o.own.pointer(&ptr)?.as_str()?, o.texts.get(&ptr)?)));
                    (ptr, Text::build(text, previous, now))
                })
                .collect()
        };
        let mut h = Sha256::new();
        match kind {
            Kind::Value | Kind::Object => {
                h.update(if kind == Kind::Value { b"v" } else { b"o" });
                if texts.is_empty() {
                    h.update(jcs(&own));
                } else {
                    h.update(jcs(&map_text(&own, "", &texts, None)));
                }
            }
            Kind::Map => h.update(b"m"),
            Kind::List => {
                h.update(b"l");
                h.update((children.len() as u64).to_be_bytes());
                for i in 0..children.len() {
                    h.update(children[&i.to_string()].hash)
                }
            }
        }
        if matches!(kind, Kind::Object | Kind::Map) {
            let mut entries: Vec<_> = children.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            for (k, n) in entries {
                h.update(serde_json::to_vec(k).unwrap());
                h.update(n.hash);
            }
        }
        Arc::new(Self {
            rev,
            srev,
            hash: h.finalize().into(),
            kind,
            own,
            children: children.into(),
            streaming: None,
            texts,
        })
    }
    fn project(&self, n: Option<usize>) -> Value {
        if n.is_some() && !self.texts.is_empty() {
            return map_text(&self.own, "", &self.texts, n);
        }
        (*self.own).clone()
    }
    pub fn document(&self, n: Option<usize>) -> Value {
        if self.kind == Kind::List {
            return Value::Array(
                (0..self.children().len())
                    .map(|i| self.children()[&i.to_string()].document(n))
                    .collect(),
            );
        }
        let mut doc = self.project(n);
        for (k, c) in self.children() {
            doc[k] = c.document(n)
        }
        doc
    }
    pub fn changes_from(&self, old: &Node, n: Option<usize>) -> Vec<Op> {
        let mut prev = old.document(n);
        let next = self.document(n);
        let mut ops = vec![];
        if let Some(size) = n {
            // Handle text positions before diffing the remaining JSON fields.
            self.window_ops("", old, size, &mut prev, &next, &mut ops);
        }
        ops.extend(diff(&prev, &next));
        ops
    }
    fn window_ops(
        &self,
        path: &str,
        old: &Node,
        size: usize,
        prev: &mut Value,
        next: &Value,
        out: &mut Vec<Op>,
    ) {
        if std::ptr::eq(self, old) {
            return;
        }
        for ptr in self.texts.keys().filter(|p| old.texts.contains_key(*p)) {
            let p = format!("{path}{ptr}");
            let a = old.own.pointer(ptr).unwrap().as_str().unwrap();
            let b = self.own.pointer(ptr).unwrap().as_str().unwrap();
            if a == b {
                continue;
            }
            let before = prev.pointer_mut(&p).unwrap();
            let after = next.pointer(&p).unwrap();
            if let Some(tail) = b
                .strip_prefix(a)
                .filter(|s| s.len() < size.saturating_add(L))
            {
                out.push(Op::Append {
                    path: child(&p, "text"),
                    tail: Tail::Text(tail.into()),
                });
                out.push(Op::Set {
                    path: child(&p, "length"),
                    value: after["length"].clone(),
                });
                if before["offset"] != after["offset"] {
                    let count =
                        after["offset"].as_u64().unwrap() - before["offset"].as_u64().unwrap();
                    out.push(Op::Trim {
                        path: child(&p, "text"),
                        count: count as usize,
                    });
                    for k in ["offset", "before"] {
                        out.push(Op::Set {
                            path: child(&p, k),
                            value: after[k].clone(),
                        })
                    }
                }
            } else {
                out.push(Op::Set {
                    path: p,
                    value: after.clone(),
                })
            }
            *before = after.clone();
        }
        for (k, v) in self.children() {
            if let Some(o) = old.children().get(k) {
                v.window_ops(&child(path, k), o, size, prev, next, out)
            }
        }
    }
    pub fn snapshot(&self, have: Option<u64>, n: Option<usize>) -> Snapshot {
        let base = have.filter(|&v| v <= self.srev);
        Snapshot {
            base,
            at: self.srev,
            hash: short(&self.hash),
            node: self.partial(base, n),
        }
    }
    pub fn partial(&self, base: Option<u64>, n: Option<usize>) -> SNode {
        if Some(self.srev) <= base {
            return SNode::Same { same: true };
        }
        let keys = || self.children().keys().cloned().collect();
        let c = self
            .children()
            .iter()
            .filter(|(_, v)| Some(v.srev) > base)
            .map(|(k, v)| (k.clone(), v.partial(base, n)))
            .collect();
        match self.kind {
            Kind::Value => SNode::Value { v: self.project(n) },
            Kind::Map => SNode::Map { m: keys(), c },
            Kind::Object => SNode::Object {
                o: self.project(n),
                k: keys(),
                c,
            },
            Kind::List => SNode::List {
                l: self.children().len(),
                c,
            },
        }
    }
}

// Substitute before cloning, so neither hashes nor windows copy hidden prefixes.
fn map_text(
    value: &Value,
    path: &str,
    texts: &BTreeMap<String, Arc<Text>>,
    window: Option<usize>,
) -> Value {
    if let Some(text) = texts.get(path) {
        return match window {
            Some(n) => json!(text.chain.window(value.as_str().unwrap(), n)),
            None => Value::String(format!("#{}", B64.encode(text.chain.hash()))),
        };
    }
    let copy = |k: &str, v: &Value| map_text(v, &child(path, k), texts, window);
    match value {
        Value::Array(a) => Value::Array(
            a.iter()
                .enumerate()
                .map(|(i, v)| copy(&i.to_string(), v))
                .collect(),
        ),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), copy(k, v))).collect()),
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::HASHED_BYTES;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Shape(Arc<AtomicUsize>);
    impl DomainShape for Shape {
        fn id(&self) -> &str {
            "incremental"
        }
        fn kind(&self, path: &str) -> Option<Kind> {
            match path {
                "" => Some(Kind::Object),
                "/tick" => None,
                "/entries" => Some(Kind::Map),
                "/entries/a" => Some(Kind::List),
                "/entries/a/0" => {
                    self.0.fetch_add(1, Ordering::Relaxed);
                    Some(Kind::Value)
                }
                _ => None,
            }
        }
        fn text_positions(&self, path: &str, _: &Value) -> Vec<String> {
            if path == "/entries/a/0" {
                vec!["/nested/0/a~1b".into()]
            } else {
                vec![]
            }
        }
    }

    fn spec(value: Arc<Value>, tick: usize) -> Spec {
        Spec::Object {
            fields: Map::from_iter([("tick".into(), json!(tick))]),
            children: [(
                "entries".into(),
                Spec::Map([("a".into(), Spec::List(vec![Spec::Value(value)]))].into()),
            )]
            .into(),
        }
    }

    #[test]
    fn shared_and_equal_leaves_skip_work() {
        let visits = Arc::new(AtomicUsize::new(0));
        let value = Arc::new(json!({"nested":[{"a/b":"x".repeat(L * 256)}]}));
        let mut tree = Tree::from_spec(Shape(visits.clone()), &spec(value.clone(), 0));
        let old = tree.clone();
        visits.store(0, Ordering::Relaxed);
        HASHED_BYTES.set(0);
        assert!(tree.commit_spec(&spec(value.clone(), 1)));
        assert_eq!(visits.load(Ordering::Relaxed), 0);
        assert!(Arc::ptr_eq(tree.get("/entries/a/0").unwrap().own(), &value));
        assert!(std::ptr::eq(
            old.get("/entries").unwrap(),
            tree.get("/entries").unwrap()
        ));
        let root = tree.root.clone();
        assert!(!tree.commit_spec(&spec(Arc::new((*value).clone()), 1)));
        assert!(Arc::ptr_eq(&root, &tree.root));
        assert_eq!(tree.rev, 2);
        let patch = json!(tree.root.partial(Some(1), Some(4)));
        assert_eq!(patch["o"]["tick"], 1);
        assert_eq!(patch["c"], json!({}));
        assert_eq!(HASHED_BYTES.get(), 0);
    }

    #[test]
    fn append_hashes_only_tail_and_reads_do_not_hash() {
        let mut text = "a".repeat(256 * L - 1);
        let leaf = |s: &str| Arc::new(json!({"nested":[{"a/b":s}]}));
        let mut tree = Tree::from_spec(Shape(Default::default()), &spec(leaf(&text), 0));
        let path = "/entries/a/0/nested/0/a~1b";
        for i in 1..=16 {
            text.push('你');
            HASHED_BYTES.set(0);
            assert!(tree.commit_spec(&spec(leaf(&text), 0)));
            assert_eq!(HASHED_BYTES.get(), 3 * i);
            let node = tree.get("/entries/a/0").unwrap();
            let window = node.document(Some(1));
            let part = tree
                .read_segment(path, 256, &tree.instance, tree.rev)
                .unwrap();
            assert_eq!(window["nested"][0]["a/b"]["before"], part.before);
            assert_eq!(part.segment, "你".repeat(i));
            assert!(tree.read_segment(path, 255, &tree.instance, 1).is_ok());
            assert_eq!(
                tree.read_segment(path, 256, &tree.instance, tree.rev - 1)
                    .unwrap_err(),
                SegmentError::Stale
            );
            assert_eq!(HASHED_BYTES.get(), 3 * i);
        }
        let doc = tree.root.document(None);
        assert_eq!(
            tree.root.hash,
            Tree::new(Shape(Default::default()), doc.clone()).root.hash
        );
        assert!(tree.commit(doc).is_none());
        text.push('!');
        HASHED_BYTES.set(0);
        let next = tree
            .commit(json!({"tick":0,"entries":{"a":[*leaf(&text)]}}))
            .unwrap();
        assert_eq!(HASHED_BYTES.get(), 49);
        assert!(
            next.read_segment(path, 256, &tree.instance, tree.rev)
                .is_err()
        );
        text.pop();
        text.pop();
        text.push('好');
        HASHED_BYTES.set(0);
        assert!(tree.commit_spec(&spec(leaf(&text), 0)));
        assert_eq!(HASHED_BYTES.get(), 48);
        assert_eq!(
            tree.read_segment(path, 255, &tree.instance, 1).unwrap_err(),
            SegmentError::Stale
        );
    }
}
