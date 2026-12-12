//! Declaration order is wire order. Never canonicalize protocol envelopes.
use crate::Op;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, Write};

pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    serde_json::to_vec(message).expect("serializable wire message")
}

// Keep counting after overflow without buffering a potentially much larger
// escaped representation. Only complete frames can leave this module.
struct Budget {
    limit: usize,
    count: usize,
    bytes: Vec<u8>,
}
impl Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.count += buf.len();
        if self.count <= self.limit {
            self.bytes.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub fn bounded<T: Serialize>(message: &T, limit: usize, sse: bool) -> Result<Vec<u8>, usize> {
    let mut output = Budget {
        limit,
        count: 0,
        bytes: Vec::new(),
    };
    if sse {
        output.write_all(b"data:").unwrap();
    }
    serde_json::to_writer(&mut output, message).expect("serializable wire message");
    if sse {
        output.write_all(b"\n\n").unwrap();
    }
    if output.count > limit {
        Err(output.count)
    } else {
        Ok(output.bytes)
    }
}
#[derive(Serialize)]
pub struct Snapshot {
    pub base: Option<u64>,
    pub at: u64,
    pub hash: String,
    pub node: SNode,
}
type Children = BTreeMap<String, SNode>;
#[derive(Serialize)]
#[serde(untagged)]
pub enum SNode {
    Value {
        v: Value,
    },
    Object {
        o: Value,
        k: Vec<String>,
        c: Children,
    },
    Map {
        m: Vec<String>,
        c: Children,
    },
    List {
        l: usize,
        c: Children,
    },
    Same {
        same: bool,
    },
}
#[derive(Serialize)]
#[serde(untagged)]
pub enum Change {
    Snapshot {
        path: String,
        snapshot: Snapshot,
    },
    Delta {
        path: String,
        from: u64,
        ops: Vec<Op>,
    },
    End {
        path: String,
        end: End,
    },
}
#[derive(Serialize, Clone, Copy)]
pub struct End {
    pub reason: &'static str,
    pub r#final: bool,
}
#[derive(Serialize)]
pub struct Check {
    pub path: String,
    pub at: u64,
    pub hash: String,
}
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub segment_bytes: usize,
    pub max_event: usize,
    pub check_ms: u64,
    pub quiet_ms: u64,
    pub heartbeat_ms: u64,
    pub outcome_depth: usize,
    pub profile: String,
}
#[derive(Serialize)]
pub struct Hello<'a> {
    pub protocol: &'static str,
    pub schema: &'a str,
    pub instance: &'a str,
    pub limits: &'a Limits,
}
#[derive(Serialize)]
pub struct Event<'a> {
    #[serde(flatten)]
    pub hello: Option<Hello<'a>>,
    pub rev: u64,
    #[serde(flatten)]
    pub body: Body<'a>,
}
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Body<'a> {
    Changes(&'a [Change]),
    Check(&'a [Check]),
    Overflow {
        bytes: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        paths: Option<&'a [Check]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        all: Option<bool>,
    },
}
