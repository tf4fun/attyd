//! Reading one segment of a text position (design §7.1): a device pages through a long text
//! with memory for one segment, chaining the states and checking them against its window's
//! `before` or the text's hash.
use serde::Serialize;

#[cfg(test)]
use super::super::hash::{self, TextRule};
use super::super::tree::Tree;
#[cfg(test)]
use super::super::window::state_wire;

/// `{ before: c_{i-1}, segment: s_i }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Segment {
    /// The chain state before the segment: 32 bytes, unpadded base64url; all zeros for the first.
    pub before: String,
    pub segment: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SegmentRead {
    Segment(Segment),
    /// The path is not a text position, or the text has no such segment.
    NotFound,
    /// `at` is a version the tree has not reached.
    Future,
    /// The segment changed after `at`.
    Stale,
}

/// Segment `index` of the text position at `path`, as it was at version `at` (a version the
/// client holds the text at).
///
/// Earlier segments never change while a text only grows; a segment changes after `at` if the
/// text was replaced or edited after it, or if the segment was not complete at `at`.
pub(crate) fn read_segment(tree: &Tree, path: &str, index: usize, at: u64) -> SegmentRead {
    use branchsync_core::SegmentError;
    match tree.core.read_segment(path, index, tree.instance(), at) {
        Ok(part) => SegmentRead::Segment(Segment { before: part.before, segment: part.segment }),
        Err(SegmentError::Future) => SegmentRead::Future,
        Err(SegmentError::NotFound) => SegmentRead::NotFound,
        Err(SegmentError::Stale) => SegmentRead::Stale,
    }
}

#[cfg(test)]
mod tests;
