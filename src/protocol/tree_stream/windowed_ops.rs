//! The ops of a commit as a client that holds text positions as windows needs them (design
//! §6.4): no event carries `N + L` bytes or more of one window's text.
use std::collections::BTreeSet;

use serde_json::Value;

use super::super::diff;
use super::super::hash::TextChain;
use super::super::tree::{Node, Tree};
use super::super::window::{self, appends, state_wire};
use super::super::{AppendTail, Op};

/// Keep the escaped pointer suffix into the deepest node, without re-encoding it.
pub(super) fn locate<'a, 'p>(tree: &'a Tree, path: &'p str) -> Option<(&'a Node, &'p str)> {
    let mut node = tree.root();
    for ((offset, _), token) in path.match_indices('/').zip(branchsync_core::tokens(path)?) {
        match node.child(&token) {
            Some(child) => node = child,
            None => return Some((node, &path[offset..])),
        }
    }
    Some((node, ""))
}

/// `value` (the new content at pointer `at` of a value node) with the text positions under it
/// held as windows. The node already indexes all declared positions.
fn window_inside(node: &Node, at: &str, value: &Value, bytes: usize) -> Value {
    let mut out = value.clone();
    for position in node.text_history().positions.keys() {
        let Some(relative) = position.strip_prefix(at) else { continue };
        if !(relative.is_empty() || relative.starts_with('/')) {
            continue;
        }
        let Some(text) = out.pointer_mut(relative) else { continue };
        if let Some(string) = text.as_str() {
            *text = serde_json::to_value(window::window_cached(string, bytes, node.text_chain(position).expect("a text chain")))
                .expect("a window serializes");
        }
    }
    out
}

/// The ops a client holding windows of `bytes` applies for the committed `op`; `tree` is the tree
/// after the commit. `replaced` holds the text positions already sent whole in this commit.
pub(crate) fn windowed(tree: &Tree, op: &Op, bytes: usize, replaced: &mut BTreeSet<String>) -> Vec<Op> {
    let path = op.path();
    let (node, at) = locate(tree, path).expect("committed op has a valid pointer");
    match op {
        Op::Remove { .. } => vec![op.clone()],
        Op::Set { path, value } => {
            if at.is_empty() {
                return vec![Op::Set { path: path.clone(), value: node.to_value_windowed(bytes) }];
            }
            vec![Op::Set { path: path.clone(), value: window_inside(node, at, value, bytes) }]
        }
        Op::Append { path, tail: AppendTail::Values { values } } => {
            if at.is_empty() {
                // A list of nodes: the items appended are the last of the list.
                let items = node.items();
                let Some(first) = items.len().checked_sub(values.len()) else { return vec![op.clone()] };
                let values = items[first..].iter().map(|item| item.to_value_windowed(bytes)).collect();
                return vec![Op::Append { path: path.clone(), tail: AppendTail::Values { values } }];
            }
            let Some((whole, _)) = node.as_value() else { return vec![op.clone()] };
            let length = whole.pointer(at).and_then(Value::as_array).map_or(0, Vec::len);
            let first = length.saturating_sub(values.len());
            let values = values
                .iter()
                .enumerate()
                .map(|(n, value)| window_inside(node, &format!("{at}/{}", first + n), value, bytes))
                .collect::<Vec<_>>();
            vec![Op::Append { path: path.clone(), tail: AppendTail::Values { values } }]
        }
        Op::Append { .. } | Op::Trim { .. } => {
            if !node.text_history().positions.contains_key(at) {
                return vec![op.clone()];
            }
            let (whole, _) = node.as_value().expect("text belongs to a value");
            let full = whole.pointer(at).and_then(Value::as_str).expect("a text position");
            let chain = node.text_chain(at).expect("a text chain");
            if let Op::Append { tail: AppendTail::Text { text }, .. } = op {
                text_append(path, full, text.len(), bytes, chain, replaced)
            } else {
                whole_window(path, full, bytes, chain, replaced)
            }
        }
    }
}

/// The text position at `path` sent whole, once per commit.
fn whole_window(path: &str, full: &str, bytes: usize, chain: &TextChain, replaced: &mut BTreeSet<String>) -> Vec<Op> {
    if !replaced.insert(path.to_string()) {
        return Vec::new();
    }
    vec![Op::Set {
        path: path.to_string(),
        value: serde_json::to_value(window::window_cached(full, bytes, chain)).expect("a window serializes"),
    }]
}

/// `appended` bytes were appended to the text position at `path`, now `full`. Below `N + L` bytes
/// it is an `append` and a new `length`, then, if the window grew past the rule, the trim of
/// whole leading segments with the new `offset` and `before`; otherwise the window is sent whole.
fn text_append(path: &str, full: &str, appended: usize, bytes: usize, chain: &TextChain, replaced: &mut BTreeSet<String>) -> Vec<Op> {
    if replaced.contains(path) {
        return Vec::new();
    }
    if !appends(appended, bytes) {
        return whole_window(path, full, bytes, chain, replaced);
    }
    let (old_offset, new_offset) = (chain.window_offset(bytes.saturating_add(appended)), chain.window_offset(bytes));
    let held = |member: &str| diff::child(path, member);
    let mut ops = vec![
        Op::Append { path: held("text"), tail: AppendTail::Text { text: full[full.len() - appended..].to_string() } },
        Op::Set { path: held("length"), value: Value::from(full.len() as u64) },
    ];
    if new_offset > old_offset {
        let units: usize = full[old_offset..new_offset].chars().map(char::len_utf16).sum();
        ops.push(Op::Trim { path: held("text"), count: units });
        ops.push(Op::Set { path: held("offset"), value: Value::from(new_offset as u64) });
        ops.push(Op::Set {
            path: held("before"),
            value: Value::String(state_wire(&chain.before(new_offset).expect("segment boundary"))),
        });
    }
    ops
}

#[cfg(test)]
mod tests;
