//! Entry and attachment projection for the revision 4 tree (docs/protocol.md).
//!
//! The memory model's entries are published as they are, except that a content
//! block carrying bytes (an image, audio or an embedded resource) is replaced
//! by an `AttachmentRef`. The reference's `id` names the block's *exact form*
//! (protocol §8), which keeps every integer exact, so two blocks that differ
//! only in an integer beyond 2^53 have different IDs; JCS hashing works over
//! doubles and cannot tell them apart.
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::canon::{AttachmentKind, AttachmentRef, AttachmentTag};
use super::timeline::{Entry, ToolItem};

/// The blocks the published entries reference, by attachment ID, as the bridge
/// retains them (protocol §8). Built while entries are published; a block is
/// served while a published entry still references it, counted per reference.
#[cfg_attr(test, derive(Clone))]
#[derive(Debug, Default, PartialEq)]
pub(crate) struct AttachmentIndex(HashMap<String, Held>);

#[cfg_attr(test, derive(Clone))]
#[derive(Debug, PartialEq)]
struct Held {
    block: Arc<Value>,
    references: usize,
}

impl AttachmentIndex {
    pub(crate) fn get(&self, id: &str) -> Option<&Value> {
        self.0.get(id).map(|held| &*held.block)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    fn reference(&mut self, id: &str, block: &Arc<Value>) {
        self.0
            .entry(id.to_string())
            .or_insert_with(|| Held {
                block: Arc::clone(block),
                references: 0,
            })
            .references += 1;
    }

    /// Drops one reference to each of `ids`; a block nothing references is no longer served.
    pub(crate) fn release(&mut self, ids: &[String]) {
        for id in ids {
            if let Some(held) = self.0.get_mut(id) {
                held.references -= 1;
                if held.references == 0 {
                    self.0.remove(id);
                }
            }
        }
    }
}

/// The exact form of a block: JCS key order and string escaping, integers
/// (`i64`, `u64`) written exactly, every other number as its parsed finite
/// `f64` in JCS number form.
pub(crate) fn exact_form(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_exact(value, &mut out);
    out
}

fn write_exact(value: &Value, out: &mut impl std::io::Write) {
    match value {
        Value::Number(n) if n.is_f64() => out
            .write_all(branchsync_core::jcs(value).as_bytes())
            .unwrap(),
        Value::Array(items) => {
            out.write_all(&[b'[']).unwrap();
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.write_all(&[b',']).unwrap();
                }
                write_exact(item, out);
            }
            out.write_all(&[b']']).unwrap();
        }
        Value::Object(map) => {
            // Keys are ordered by their UTF-16 code units.
            let mut members: Vec<_> = map.iter().collect();
            members.sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
            out.write_all(&[b'{']).unwrap();
            for (index, (key, value)) in members.into_iter().enumerate() {
                if index > 0 {
                    out.write_all(&[b',']).unwrap();
                }
                serde_json::to_writer(&mut *out, key).expect("a string serializes");
                out.write_all(&[b':']).unwrap();
                write_exact(value, out);
            }
            out.write_all(&[b'}']).unwrap();
        }
        // serde_json writes integers exactly, including u64 values outside the JCS safe range.
        scalar => serde_json::to_writer(out, scalar).expect("a JSON scalar serializes"),
    }
}

/// An attachment's ID: the lowercase hex SHA-256 of the block's exact form.
pub(crate) fn attachment_id(block: &Value) -> String {
    // Stream the canonical representation into the digest. In particular, no
    // allocation here should be proportional to a base64 string's length.
    struct Sink(Sha256);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink(Sha256::new());
    write_exact(block, &mut sink);
    sink.0
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A byte-carrying block's kind, MIME type and (for a resource) URI.
fn byte_block(block: &Value) -> Option<(AttachmentKind, Option<String>, Option<String>)> {
    let text = |value: &Value| value.as_str().map(String::from);
    match block.get("type").and_then(Value::as_str)? {
        "image" => Some((AttachmentKind::Image, text(&block["mimeType"]), None)),
        "audio" => Some((AttachmentKind::Audio, text(&block["mimeType"]), None)),
        "resource" => {
            let resource = &block["resource"];
            Some((
                AttachmentKind::Resource,
                text(&resource["mimeType"]),
                text(&resource["uri"]),
            ))
        }
        _ => None,
    }
}

/// A content block as it is published: text and resource links stay inline with
/// their annotations and `_meta`; a byte-carrying block becomes a reference and
/// is kept in `index`.
#[cfg(test)]
pub(crate) fn publish_block(block: &Value, index: &mut AttachmentIndex) -> Value {
    reference(&Arc::new(block.clone()), index, &mut Vec::new()).unwrap_or_else(|| block.clone())
}

fn reference(
    block: &Arc<Value>,
    index: &mut AttachmentIndex,
    ids: &mut Vec<String>,
) -> Option<Value> {
    let (kind, mime_type, uri) = byte_block(block)?;
    let id = attachment_id(block);
    index.reference(&id, block);
    ids.push(id.clone());
    Some(
        serde_json::to_value(AttachmentRef {
            r#type: AttachmentTag::Attachment,
            id,
            block: kind,
            mime_type,
            uri,
        })
        .expect("a reference serializes"),
    )
}

/// An entry as it is published: its content blocks as `publish_block` writes them.
#[cfg(test)]
pub(crate) fn publish_entry(entry: &Entry, index: &mut AttachmentIndex) -> Value {
    publish_entry_referencing(entry, index).0
}

/// `publish_entry`, with the attachment IDs the published entry references, once per
/// reference: what `AttachmentIndex::release` is given when the entry is replaced.
pub(crate) fn publish_entry_referencing(entry: &Entry, index: &mut AttachmentIndex) -> (Value, Vec<String>) {
    let mut ids = Vec::new();
    // Clone only the envelope and Arc handles, then substitute before serde
    // sees the payload. Inline values pass through the ordinary entry codec.
    let mut projected;
    let mut replace = |block: &mut Arc<Value>| {
        if let Some(value) = reference(block, index, &mut ids) {
            *block = Arc::new(value);
        }
    };
    let entry = match entry {
        Entry::Plan(_) => entry,
        _ => {
            projected = entry.clone();
            match &mut projected {
                Entry::Message(message) => {
                    for chunk in &mut message.chunks {
                        replace(&mut chunk.content);
                    }
                }
                Entry::Compaction(compaction) => {
                    for chunk in &mut compaction.summary {
                        replace(&mut chunk.content);
                    }
                }
                Entry::Tool(tool) => {
                    for item in tool.call.content.iter_mut().flatten() {
                        if let ToolItem::Block { content, .. } = item {
                            replace(content);
                        }
                    }
                }
                Entry::Plan(_) => unreachable!(),
            }
            &projected
        }
    };
    (serde_json::to_value(entry).expect("entries serialize"), ids)
}

#[cfg(test)]
mod tests;
