//! The snapshot of a path, whole or from the version a client holds (design §6.3).

use super::super::digest;
use super::super::tree::Tree;
use super::wire::{SNode, Snapshot};

#[cfg(test)]
impl From<branchsync_core::wire::SNode> for SNode {
    fn from(node: branchsync_core::wire::SNode) -> Self {
        use branchsync_core::wire::SNode as Core;
        let children =
            |c: std::collections::BTreeMap<String, Core>| c.into_iter().map(|(key, node)| (key, node.into())).collect();
        match node {
            Core::Value { v } => Self::Value { v },
            Core::Object { o, k, c } => Self::Object { o, k, c: children(c) },
            Core::Map { m, c } => Self::Map { m, c: children(c) },
            Core::List { l, c } => Self::List { l, c: children(c) },
            Core::Same { same } => Self::Same { same },
        }
    }
}

/// The snapshot of `path` for a client that holds version `have` of it, or holds nothing.
/// A node with `srev ≤ have` is omitted (the client keeps its own); a value node that changed
/// is sent whole; a container that changed is sent as its structure and the children that
/// changed. `None` when `path` is not in the tree.
#[cfg(test)]
pub(crate) fn snapshot(tree: &Tree, path: &str, have: Option<u64>) -> Option<Snapshot> {
    snapshot_windowed(tree, path, have, None)
}

/// `snapshot`, with the text positions held as windows of `window` bytes (design §6.4).
pub(crate) fn snapshot_windowed(tree: &Tree, path: &str, have: Option<u64>, window: Option<usize>) -> Option<Snapshot> {
    let node = tree.get(path)?;
    let at = node.srev();
    let node_of = match have {
        Some(have) => node.partial(have, window),
        None => SNode::Value { v: node.document(window) },
    };
    Some(Snapshot { base: have, at, hash: digest::wire(&node.hash()), node: node_of })
}

#[cfg(test)]
mod tests;
