use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const L: usize = 4096;
pub type Hash = [u8; 32];
pub fn short(h: &Hash) -> String {
    B64.encode(&h[..16])
}
pub fn random_id() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("OS entropy");
    B64.encode(bytes)
}
pub fn valid_id(id: &str) -> bool {
    id.len() == 22 && B64.decode(id).is_ok()
}

pub fn jcs(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let parts = keys
                .into_iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap(), jcs(&m[k])))
                .collect::<Vec<_>>();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(jcs).collect::<Vec<_>>().join(",")),
        Value::Number(n) => ryu_js::Buffer::new()
            .format_finite(n.as_f64().unwrap())
            .to_owned(),
        _ => v.to_string(),
    }
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub fn segments(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let (part, rest) = text.split_at(floor_char_boundary(text, L));
        text = rest;
        Some(part)
    })
}
pub fn chain(before: Hash, part: &str) -> Hash {
    #[cfg(test)]
    HASHED_BYTES.set(HASHED_BYTES.get() + part.len());
    Sha256::new()
        .chain_update(before)
        .chain_update(part)
        .finalize()
        .into()
}
#[cfg(test)]
thread_local! { pub(crate) static HASHED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// Segment boundaries and SHA-256 prefix states, without retaining the source text.
#[derive(Clone, Debug, Default)]
pub struct TextChain {
    ends: Vec<(usize, Hash)>,
    // Segment containing byte i*L. UTF-8 can shorten each full segment by up
    // to three bytes, so division alone cannot locate a distant boundary.
    buckets: Vec<usize>,
}

impl TextChain {
    pub fn new(text: &str) -> Self {
        let mut result = Self::default();
        result.extend(text);
        result
    }

    pub fn len(&self) -> usize {
        self.ends.last().map_or(0, |e| e.0)
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub fn segment_count(&self) -> usize {
        self.ends.len()
    }

    pub fn hash(&self) -> Hash {
        text_hash(self.len(), self.ends.last().map_or([0; 32], |e| e.1), "")
    }

    /// Extend from the complete new text. Caller guarantees the old bytes
    /// are unchanged; only the unfinished segment and suffix are read.
    pub fn extend(&mut self, text: &str) {
        let length = self.len();
        assert!(text.len() >= length);
        if text.len() == length {
            return;
        }
        if let Some((start, _, _)) = self.segment(self.segment_count().saturating_sub(1))
            && floor_char_boundary(&text[start..], L) + start > length
        {
            self.ends.pop();
            self.buckets.truncate(start.div_ceil(L));
        }
        let (mut offset, mut state) = self.ends.last().copied().unwrap_or_default();
        for part in segments(&text[offset..]) {
            offset += part.len();
            state = chain(state, part);
            self.buckets.resize(offset.div_ceil(L), self.ends.len());
            self.ends.push((offset, state));
        }
    }

    // Compare each byte at most once, stopping at the first changed segment.
    pub(crate) fn common_segments(&self, old: &str, new: &str) -> usize {
        assert_eq!(old.len(), self.len());
        let mut start = 0;
        for (i, &(end, _)) in self.ends.iter().enumerate() {
            if new.as_bytes().get(start..end) != Some(&old.as_bytes()[start..end]) {
                return i;
            }
            start = end;
        }
        self.segment_count()
    }

    pub(crate) fn truncate(&mut self, count: usize) {
        self.ends.truncate(count);
        self.buckets.truncate(self.len().div_ceil(L));
    }

    /// Update from an arbitrary edit, verifying the prefix before reusing it.
    pub fn update(&mut self, old: &str, new: &str) {
        self.truncate(self.common_segments(old, new));
        self.extend(new);
    }

    /// (start, exclusive end, state before start).
    pub fn segment(&self, index: usize) -> Option<(usize, usize, Hash)> {
        let end = self.ends.get(index)?.0;
        let (start, state) = index.checked_sub(1).map_or((0, [0; 32]), |i| self.ends[i]);
        Some((start, end, state))
    }

    fn boundary(&self, byte: usize) -> (usize, Hash) {
        if byte == self.len() {
            return self.ends.last().copied().unwrap_or_default();
        }
        let mut i = self.buckets[byte / L];
        // At most two boundaries in a bucket (non-final segments >= L-3).
        while self.ends[i].0 <= byte {
            i += 1;
        }
        i.checked_sub(1).map_or((0, [0; 32]), |j| self.ends[j])
    }

    pub fn before(&self, offset: usize) -> Option<Hash> {
        if offset > self.len() {
            return None;
        }
        let (start, state) = self.boundary(offset);
        (start == offset).then_some(state)
    }

    pub fn window_offset(&self, bytes: usize) -> usize {
        assert!(bytes > 0);
        self.boundary(self.len().saturating_sub(bytes)).0
    }

    /// Project the indexed text, copying only the requested tail.
    pub fn window(&self, text: &str, bytes: usize) -> Window {
        assert_eq!(text.len(), self.len());
        let offset = self.window_offset(bytes);
        Window {
            before: B64.encode(self.before(offset).unwrap()),
            offset,
            length: self.len(),
            text: text[offset..].into(),
        }
    }
}
pub fn text_hash(length: usize, before: Hash, text: &str) -> Hash {
    let last = segments(text).fold(before, chain);
    Sha256::new()
        .chain_update(b"t")
        .chain_update((length as u64).to_be_bytes())
        .chain_update(last)
        .finalize()
        .into()
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Window {
    pub before: String,
    pub length: usize,
    pub offset: usize,
    pub text: String,
}
impl Window {
    pub fn new(text: &str, n: usize) -> Self {
        assert!(n > 0);
        let mut offset = 0;
        let mut state = [0; 32];
        for part in segments(text) {
            if text.len() - offset - part.len() < n {
                break;
            }
            state = chain(state, part);
            offset += part.len();
        }
        Self {
            before: B64.encode(state),
            length: text.len(),
            offset,
            text: text[offset..].into(),
        }
    }
    pub fn hash(&self) -> Option<Hash> {
        let before: Hash = B64.decode(&self.before).ok()?.try_into().ok()?;
        if self.offset.checked_add(self.text.len())? != self.length
            || (self.offset == 0 && before != [0; 32])
        {
            return None;
        }
        Some(text_hash(self.length, before, &self.text))
    }
}

/// Replace only declared positions, never arbitrary fields named "text".
pub fn normalized(value: &Value, positions: &[String]) -> Option<Value> {
    let mut out = value.clone();
    for ptr in positions {
        let slot = out.pointer_mut(ptr)?;
        let hash = if let Some(s) = slot.as_str() {
            text_hash(s.len(), [0; 32], s)
        } else {
            serde_json::from_value::<Window>(slot.clone())
                .ok()?
                .hash()?
        };
        *slot = Value::String(format!("#{}", B64.encode(hash)));
    }
    Some(out)
}
