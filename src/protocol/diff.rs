//! JSON Pointer ops (protocol §5.3): the generic diff the bridge uses for
//! small values, and the patcher every replica applies.
pub(crate) use branchsync_core::child;
use branchsync_core::{Op as Patch, Tail};
use serde_json::Value;

use super::{AppendTail, Op};

/// How the diff treats a changed string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Text {
    /// Growth appends; anything else is a `set`.
    Grow,
    /// A bounded tail (terminal output): front trimming plus growth.
    Tail,
}

/// BranchSync walks the JSON and emits relative paths. Adapt only the v2
/// policies: empty values grow by set, shrinking arrays are replaced, and
/// only terminal tails trim (in UTF-16 units, never byte counts).
pub(crate) fn diff(
    path: &str,
    old: &Value,
    new: &Value,
    text: &impl Fn(&str) -> Text,
    ops: &mut Vec<Op>,
) {
    for patch in branchsync_core::diff(old, new) {
        let op = match patch {
            Patch::Remove { path: p } => Op::Remove {
                path: format!("{path}{p}"),
            },
            Patch::Append { path: p, tail } => {
                let path = format!("{path}{p}");
                match (old.pointer(&p), tail) {
                    (Some(Value::String(s)), Tail::Text(text)) if s.is_empty() => Op::Set {
                        path,
                        value: Value::String(text),
                    },
                    (Some(Value::Array(a)), Tail::Values(values)) if a.is_empty() => Op::Set {
                        path,
                        value: Value::Array(values),
                    },
                    (_, Tail::Text(text)) => Op::Append {
                        path,
                        tail: AppendTail::Text { text },
                    },
                    (_, Tail::Values(values)) => Op::Append {
                        path,
                        tail: AppendTail::Values { values },
                    },
                }
            }
            Patch::Set { path: p, value } => Op::Set {
                path: format!("{path}{p}"),
                value,
            },
            Patch::Trim { path: p, .. } => Op::Set {
                value: new.pointer(&p).expect("trim target").clone(),
                path: format!("{path}{p}"),
            },
        };
        if let Op::Set {
            path: full,
            value: Value::String(after),
        } = &op
            && text(full) == Text::Tail
            && let Some(before) = old.pointer(&full[path.len()..]).and_then(Value::as_str)
            && diff_tail(full, before, after, ops)
        {
            continue;
        }
        ops.push(op);
    }
}

/// Keep the original set if no terminal output survived.
fn diff_tail(path: &str, old: &str, new: &str, ops: &mut Vec<Op>) -> bool {
    let start = tail_overlap(old, new);
    if start == old.len() {
        return false;
    }
    if start > 0 {
        ops.push(Op::Trim {
            path: path.into(),
            count: old[..start].encode_utf16().count(),
        });
    }
    let appended = &new[old.len() - start..];
    if !appended.is_empty() {
        ops.push(Op::Append {
            path: path.into(),
            tail: AppendTail::Text {
                text: appended.into(),
            },
        });
    }
    true
}

/// The smallest byte offset `start` at a character boundary such that
/// `old[start..]` is a prefix of `new`, or `old.len()` when only the empty
/// suffix is. Linear: the prefix function of `new`, then a scan of `old`.
fn tail_overlap(old: &str, new: &str) -> usize {
    let pattern = new.as_bytes();
    let mut failure = vec![0; pattern.len()];
    let mut matched = 0;
    for index in 1..pattern.len() {
        while matched > 0 && pattern[index] != pattern[matched] {
            matched = failure[matched - 1];
        }
        if pattern[index] == pattern[matched] {
            matched += 1;
        }
        failure[index] = matched;
    }
    matched = 0;
    for &byte in old.as_bytes() {
        while matched > 0 && (matched == pattern.len() || byte != pattern[matched]) {
            matched = failure[matched - 1];
        }
        if matched < pattern.len() && byte == pattern[matched] {
            matched += 1;
        }
    }
    // The longest suffix of `old` that prefixes `new`. A match always starts at
    // a character boundary: both strings are UTF-8 and the match is a prefix.
    old.len() - matched
}

/// Convert a v2 trim to a byte boundary before applying the atomic patch.
#[cfg(test)]
pub(crate) fn apply(document: &mut Value, op: &Op) -> Result<(), branchsync_core::InvalidPatch> {
    let patch = match op.clone() {
        Op::Set { path, value } => Patch::Set { path, value },
        Op::Remove { path } => Patch::Remove { path },
        Op::Append { path, tail } => Patch::Append {
            path,
            tail: match tail {
                AppendTail::Text { text } => Tail::Text(text),
                AppendTail::Values { values } => Tail::Values(values),
            },
        },
        Op::Trim { path, count } => {
            let count = match document.pointer(&path).and_then(Value::as_str) {
                Some(text) => {
                    let mut units = 0;
                    text.char_indices()
                        .find_map(|(byte, ch)| {
                            let at = units;
                            units += ch.len_utf16();
                            (at == count).then_some(byte)
                        })
                        .or_else(|| (units == count).then_some(text.len()))
                        .ok_or(branchsync_core::InvalidPatch)?
                }
                None => count,
            };
            Patch::Trim { path, count }
        }
    };
    branchsync_core::apply(document, &[patch])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn grow(_: &str) -> Text {
        Text::Grow
    }

    fn ops(old: &Value, new: &Value, text: impl Fn(&str) -> Text) -> Vec<Op> {
        let mut ops = Vec::new();
        diff("", old, new, &text, &mut ops);
        let mut replica = old.clone();
        for op in &ops {
            apply(&mut replica, op).unwrap();
        }
        assert_eq!(&replica, new, "{ops:?}");
        ops
    }

    #[test]
    fn objects_diff_per_key_and_escape_pointer_tokens() {
        let old = json!({ "keep": 1, "drop": 2, "a/b": { "x": 1 }, "t~": "v" });
        let new = json!({ "keep": 1, "a/b": { "x": 2 }, "t~": "v", "add": [1] });
        assert_eq!(
            serde_json::to_value(ops(&old, &new, grow)).unwrap(),
            json!([
                { "op": "remove", "path": "/drop" },
                { "op": "set", "path": "/a~1b/x", "value": 2 },
                { "op": "set", "path": "/add", "value": [1] },
            ])
        );
    }

    #[test]
    fn arrays_fold_in_place_append_tails_and_replace_when_shrinking() {
        let old = json!({ "updates": [{ "id": 1, "status": "running" }, { "id": 2 }] });
        let new = json!({ "updates": [{ "id": 1, "status": "done" }, { "id": 2 }, { "id": 3 }] });
        assert_eq!(
            serde_json::to_value(ops(&old, &new, grow)).unwrap(),
            json!([
                { "op": "set", "path": "/updates/0/status", "value": "done" },
                { "op": "append", "path": "/updates", "values": [{ "id": 3 }] },
            ])
        );
        let shrunk = json!({ "updates": [{ "id": 9 }] });
        assert_eq!(
            serde_json::to_value(ops(&old, &shrunk, grow)).unwrap(),
            json!([{ "op": "set", "path": "/updates", "value": [{ "id": 9 }] }])
        );
        let grown = json!({ "updates": [1] });
        assert_eq!(
            serde_json::to_value(ops(&json!({ "updates": [] }), &grown, grow)).unwrap(),
            json!([{ "op": "set", "path": "/updates", "value": [1] }])
        );
    }

    #[test]
    fn text_growth_appends_and_other_changes_set() {
        let old = json!({ "text": "Hello", "title": "a" });
        let new = json!({ "text": "Hello, world", "title": "b" });
        assert_eq!(
            serde_json::to_value(ops(&old, &new, grow)).unwrap(),
            json!([
                { "op": "append", "path": "/text", "text": ", world" },
                { "op": "set", "path": "/title", "value": "b" },
            ])
        );
    }

    #[test]
    fn suffixes_and_empty_growth_keep_the_v2_set_shape() {
        let old = json!({"tags": ["a", "b"], "title": "😀ok", "empty": ""});
        let new = json!({"tags": ["b"], "title": "ok", "empty": "first"});
        assert_eq!(
            serde_json::to_value(ops(&old, &new, grow)).unwrap(),
            json!([
                {"op": "set", "path": "/tags", "value": ["b"]},
                {"op": "set", "path": "/title", "value": "ok"},
                {"op": "set", "path": "/empty", "value": "first"},
            ])
        );
    }

    #[test]
    fn bounded_tails_trim_utf16_units_and_append() {
        let tail = |path: &str| {
            if path.ends_with("/output") {
                Text::Tail
            } else {
                Text::Grow
            }
        };
        let old = json!({ "t": { "output": "😀ab\ncd" } });
        let new = json!({ "t": { "output": "ab\ncdef" } });
        assert_eq!(
            serde_json::to_value(ops(&old, &new, tail)).unwrap(),
            json!([
                { "op": "trim", "path": "/t/output", "count": 2 },
                { "op": "append", "path": "/t/output", "text": "ef" },
            ])
        );
        // Repetitive output: any overlap gives the same document.
        ops(
            &json!({ "t": { "output": "aaaa" } }),
            &json!({ "t": { "output": "aaab" } }),
            tail,
        );
        // Only trimming.
        assert_eq!(
            serde_json::to_value(ops(
                &json!({ "t": { "output": "abcd" } }),
                &json!({ "t": { "output": "cd" } }),
                tail,
            ))
            .unwrap(),
            json!([{ "op": "trim", "path": "/t/output", "count": 2 }])
        );
        // No overlap at all.
        assert_eq!(
            serde_json::to_value(ops(
                &json!({ "t": { "output": "abc" } }),
                &json!({ "t": { "output": "xyz" } }),
                tail,
            ))
            .unwrap(),
            json!([{ "op": "set", "path": "/t/output", "value": "xyz" }])
        );
    }

    #[test]
    fn violations_are_errors_not_silent_repairs() {
        let mut document = json!({ "a": [1, 2], "s": "😀x", "n": 1 });
        for op in [
            json!({ "op": "set", "path": "/missing/leaf", "value": 1 }),
            json!({ "op": "set", "path": "/a/2", "value": 1 }),
            json!({ "op": "set", "path": "/a/01", "value": 1 }),
            json!({ "op": "remove", "path": "/missing" }),
            json!({ "op": "remove", "path": "" }),
            json!({ "op": "append", "path": "/n", "values": [1] }),
            json!({ "op": "append", "path": "/a", "text": "x" }),
            json!({ "op": "trim", "path": "/a", "count": 3 }),
            json!({ "op": "trim", "path": "/s", "count": 1 }),
            json!({ "op": "trim", "path": "/s", "count": 4 }),
            json!({ "op": "set", "path": "a", "value": 1 }),
            json!({ "op": "set", "path": "/~2", "value": 1 }),
        ] {
            let op: Op = serde_json::from_value(op).unwrap();
            assert!(apply(&mut document, &op).is_err(), "{op:?}");
        }
        assert_eq!(document, json!({ "a": [1, 2], "s": "😀x", "n": 1 }));

        let op: Op =
            serde_json::from_value(json!({ "op": "trim", "path": "/s", "count": 2 })).unwrap();
        apply(&mut document, &op).unwrap();
        let op: Op = serde_json::from_value(json!({ "op": "remove", "path": "/a/0" })).unwrap();
        apply(&mut document, &op).unwrap();
        let op: Op =
            serde_json::from_value(json!({ "op": "set", "path": "", "value": [] })).unwrap();
        assert_eq!(document, json!({ "a": [2], "s": "x", "n": 1 }));
        apply(&mut document, &op).unwrap();
        assert_eq!(document, json!([]));
    }
}
