//! Text windows (docs/protocol-r4-design.md §6.4): a client that follows a path with
//! `window=<path>:<N>` holds each text position under it as the shortest run of whole trailing
//! segments of at least `N` bytes, with what it needs to verify and continue the hash.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;

#[cfg(test)]
use serde_json::Value;

use super::hash::{self, Hash, L};
#[cfg(test)]
use super::hash::{TextRule, ZERO};

/// A text position held as a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TextWindow {
    /// UTF-8 bytes of the whole text.
    pub length: u64,
    /// Bytes before the window: a segment boundary.
    pub offset: u64,
    /// The chain state before the window's first segment: 32 bytes, unpadded base64url; all
    /// zeros when `offset` is 0.
    pub before: String,
    /// The segments from `offset` to the end.
    pub text: String,
}

/// The chain state as it goes on the wire.
pub(crate) fn state_wire(state: &Hash) -> String {
    URL_SAFE_NO_PAD.encode(state)
}

/// The byte offset of the first segment of the window of `text` for `bytes = N`: the shortest
/// run of whole trailing segments of at least `N` bytes, or 0 when the text is shorter.
#[cfg(test)]
pub(crate) fn window_offset(text: &str, bytes: usize) -> usize {
    branchsync_core::Window::new(text, bytes).offset
}

/// The chain state before the segment of `text` that starts at `offset` (a segment boundary).
#[cfg(test)]
pub(crate) fn state_before(text: &str, offset: usize) -> Hash {
    hash::segments(&text[..offset]).fold(ZERO, branchsync_core::chain)
}

impl From<branchsync_core::Window> for TextWindow {
    fn from(held: branchsync_core::Window) -> Self {
        Self { length: held.length as u64, offset: held.offset as u64, before: held.before, text: held.text }
    }
}

#[cfg(test)]
pub(crate) fn window(text: &str, bytes: usize) -> TextWindow {
    branchsync_core::Window::new(text, bytes).into()
}

/// A window whose prefix chain was already computed by the published node.
pub(crate) fn window_cached(text: &str, bytes: usize, chain: &hash::TextChain) -> TextWindow {
    chain.window(text, bytes).into()
}

#[cfg(test)]
pub(crate) fn window_value(rule: TextRule, value: &Value, bytes: usize) -> Value {
    let mut out = value.clone();
    for pointer in hash::text_pointers(rule, value) {
        let slot = out.pointer_mut(&pointer).unwrap();
        *slot = serde_json::to_value(window(slot.as_str().unwrap(), bytes)).expect("a window serializes");
    }
    out
}

/// The hash of a value that holds its text positions as windows, as a client computes it
/// (design §5, §6.4): each window hashes as the whole text it stands for. `None` when a text
/// position is not a window.
#[cfg(test)]
pub(crate) fn windowed_value_hash(rule: TextRule, windowed: &Value) -> Option<Hash> {
    use sha2::{Digest, Sha256};
    let positions = hash::text_pointers(rule, windowed);
    if positions.iter().any(|p| windowed.pointer(p).is_some_and(Value::is_string)) {
        return None;
    }
    let replaced = branchsync_core::normalized(windowed, &positions)?;
    let mut hasher = Sha256::new();
    hasher.update(b"v");
    hasher.update(super::canon::canonical_json(&replaced));
    Some(hasher.finalize().into())
}

/// Whether appending `appended` bytes to a window is sent as an `append` (design §6.4): the
/// decision depends on the appended bytes alone, so a client needs at most the window it holds
/// plus one event's text.
pub(crate) fn appends(appended: usize, bytes: usize) -> bool {
    appended < bytes.saturating_add(L)
}

#[cfg(test)]
mod tests;
