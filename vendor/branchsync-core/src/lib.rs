//! BranchSync v1 state and wire primitives.
mod hash;
mod pacing;
mod patch;
mod subscriber;
mod target;
mod tree;
pub mod wire;
pub use hash::*;
pub use pacing::*;
pub use patch::*;
pub use subscriber::*;
pub use target::*;
pub use tree::*;

pub const MAX_REV: u64 = (1 << 53) - 1;

pub fn child(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}

pub fn tokens(path: &str) -> Option<Vec<String>> {
    if path.is_empty() {
        return Some(vec![]);
    }
    path.strip_prefix('/')?
        .split('/')
        .map(|s| {
            let mut chars = s.chars();
            let mut out = String::new();
            while let Some(c) = chars.next() {
                out.push(if c == '~' {
                    match chars.next()? {
                        '0' => '~',
                        '1' => '/',
                        _ => return None,
                    }
                } else {
                    c
                });
            }
            Some(out)
        })
        .collect()
}
