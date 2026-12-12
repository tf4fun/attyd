use crate::{child, tokens};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    Set {
        path: String,
        value: Value,
    },
    Remove {
        path: String,
    },
    Append {
        path: String,
        #[serde(flatten)]
        tail: Tail,
    },
    Trim {
        path: String,
        count: usize,
    },
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tail {
    Text(String),
    Values(Vec<Value>),
}

#[derive(Debug)]
pub struct InvalidPatch;

/// Apply atomically, including failures late in the batch.
pub fn apply(doc: &mut Value, ops: &[Op]) -> Result<(), InvalidPatch> {
    let mut next = doc.clone();
    for op in ops {
        let path = match op {
            Op::Set { path, .. }
            | Op::Remove { path }
            | Op::Append { path, .. }
            | Op::Trim { path, .. } => path,
        };
        let keys = tokens(path).ok_or(InvalidPatch)?;
        match op {
            Op::Set { value, .. } => {
                if let Some(slot) = next.pointer_mut(path) {
                    *slot = value.clone()
                } else {
                    let (parent, _) = path.rsplit_once('/').ok_or(InvalidPatch)?;
                    next.pointer_mut(parent)
                        .and_then(Value::as_object_mut)
                        .ok_or(InvalidPatch)?
                        .insert(keys.last().unwrap().clone(), value.clone());
                }
            }
            Op::Remove { .. } => {
                let (parent, k) = path.rsplit_once('/').ok_or(InvalidPatch)?;
                match next.pointer_mut(parent).ok_or(InvalidPatch)? {
                    Value::Object(m) => {
                        m.shift_remove(keys.last().unwrap()).ok_or(InvalidPatch)?;
                    }
                    Value::Array(a) => {
                        let i = k.parse::<usize>().map_err(|_| InvalidPatch)?;
                        if i >= a.len() || k != i.to_string() {
                            return Err(InvalidPatch);
                        }
                        a.remove(i);
                    }
                    _ => return Err(InvalidPatch),
                }
            }
            Op::Append { tail, .. } => match (next.pointer_mut(path), tail) {
                (Some(Value::String(s)), Tail::Text(t)) => s.push_str(t),
                (Some(Value::Array(a)), Tail::Values(v)) => a.extend_from_slice(v),
                _ => return Err(InvalidPatch),
            },
            Op::Trim { count, .. } => match next.pointer_mut(path) {
                Some(Value::String(s)) if s.is_char_boundary(*count) => {
                    s.drain(..*count);
                }
                Some(Value::Array(a)) if *count <= a.len() => {
                    a.drain(..*count);
                }
                _ => return Err(InvalidPatch),
            },
        }
    }
    *doc = next;
    Ok(())
}

pub fn diff(old: &Value, new: &Value) -> Vec<Op> {
    let mut ops = vec![];
    walk("", old, new, &mut ops);
    ops
}
fn walk(path: &str, old: &Value, new: &Value, out: &mut Vec<Op>) {
    if old == new {
        return;
    }
    let set = || Op::Set {
        path: path.into(),
        value: new.clone(),
    };
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys().filter(|k| !b.contains_key(*k)) {
                out.push(Op::Remove {
                    path: child(path, k),
                })
            }
            for (k, v) in b {
                let p = child(path, k);
                if let Some(prev) = a.get(k) {
                    walk(&p, prev, v, out)
                } else {
                    out.push(Op::Set {
                        path: p,
                        value: v.clone(),
                    })
                }
            }
        }
        (Value::String(a), Value::String(b)) if b.starts_with(a) => out.push(Op::Append {
            path: path.into(),
            tail: Tail::Text(b[a.len()..].into()),
        }),
        (Value::String(a), Value::String(b)) if a.ends_with(b) => out.push(Op::Trim {
            path: path.into(),
            count: a.len() - b.len(),
        }),
        (Value::Array(a), Value::Array(b)) if a.ends_with(b) => out.push(Op::Trim {
            path: path.into(),
            count: a.len() - b.len(),
        }),
        (Value::Array(a), Value::Array(b)) if a.len() <= b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                walk(&child(path, &i.to_string()), x, y, out)
            }
            if b.len() > a.len() {
                out.push(Op::Append {
                    path: path.into(),
                    tail: Tail::Values(b[a.len()..].to_vec()),
                })
            }
        }
        _ => out.push(set()),
    }
}
