//! The query of `GET /bs/v1/stream` (design §6.1).
use std::collections::BTreeMap;

use super::super::documents::{ErrorCode, ProtocolError};
use super::super::tree::unescape;
use branchsync_core::{K, L, MAX_REV, wire::Limits};

/// One path a stream follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Follow {
    pub path: String,
    /// The path version the client holds and has applied without error, or verified.
    pub have: Option<u64>,
    /// Hold the text positions under the path as windows of this many bytes (§6.4).
    pub window: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StreamQuery {
    /// The instance the client's holdings belong to; none when it holds nothing.
    pub instance: Option<String>,
    pub follow: Vec<Follow>,
    /// The working directory to load an unheld session with, by session ID (§7.2).
    pub cwd: BTreeMap<String, String>,
    pub hashes: BTreeMap<String, String>,
    pub check_ms: Option<u64>,
    pub quiet_ms: Option<u64>,
    pub profile: Option<String>,
    pub max_event: Option<usize>,
    pub max_response: Option<usize>,
}

impl StreamQuery {
    pub fn limits(&self) -> Limits {
        Limits {
            segment_bytes: L,
            max_event: self.max_event.unwrap_or(1 << 20),
            check_ms: self.check_ms.unwrap_or(2000),
            quiet_ms: self.quiet_ms.unwrap_or(500),
            heartbeat_ms: super::HEARTBEAT.as_millis() as u64,
            outcome_depth: K,
            profile: self.profile.clone().unwrap_or_else(|| "strict".into()),
        }
    }
}

fn invalid(message: String) -> ProtocolError {
    ProtocolError::new(ErrorCode::InvalidRequest, message)
}

/// Whether `path` is a JSON Pointer naming a node below the root: it starts with `/` and
/// every `~` is `~0` or `~1`.
pub(crate) fn is_path(path: &str) -> bool {
    path.len() > 1 && branchsync_core::tokens(path).is_some()
}

/// Whether the tree has a node at `path` (design §4.2): the shape `shared/tree-shape.ts` writes
/// down. A position inside a value, such as `/sessions/s/controls/modes`, is no node and cannot be
/// followed: it could never exist, and following it would hold and load its session for nothing.
pub(crate) fn is_node(path: &str) -> bool {
    let Some(tokens) = branchsync_core::tokens(path) else {
        return false;
    };
    let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
    // A collection is itself, or one item of it.
    let collection = |rest: &[&str]| rest.len() <= 1;
    let session_child = |rest: &[&str]| match rest {
        ["controls" | "op" | "opDetail", tail @ ..] => tail.is_empty(),
        [
            "ops" | "prompts" | "turns" | "entries" | "interactions" | "urlFlows" | "terminals",
            tail @ ..,
        ] => collection(tail),
        _ => false,
    };
    match tokens.as_slice() {
        ["global"] | ["catalog"] | ["sessions"] | ["views"] => true,
        ["global", rest @ ..] => match rest {
            ["op" | "opDetail" | "diagnostics", tail @ ..] => tail.is_empty(),
            [
                "ops" | "sessions" | "loadFailures" | "interactions" | "urlFlows" | "terminals",
                tail @ ..,
            ] => collection(tail),
            _ => false,
        },
        ["catalog", rest @ ..] => match rest {
            ["op" | "opDetail", tail @ ..] => tail.is_empty(),
            ["ops" | "pages" | "interactions" | "urlFlows", tail @ ..] => collection(tail),
            _ => false,
        },
        ["sessions", _id] => true,
        ["sessions", _id, rest @ ..] => session_child(rest),
        ["views", _id, rest @ ..] => match rest {
            ["device"] | ["device", "status" | "interaction" | "output"] => true,
            [] | ["output"] | ["output", "latest"] | ["history"] => true,
            ["history", _] | ["history", _, _] => true,
            ["history", _instance, _rev, "output" | "turn"] => true,
            ["history", _instance, _rev, "output", _start] => true,
            ["history", _instance, _rev, "turn", _start] => true,
            [
                "history",
                _instance,
                _rev,
                "turn",
                _start,
                "entries",
                tail @ ..,
            ] => collection(tail),
            _ => false,
        },
        _ => false,
    }
}

/// Whether one of the paths contains the other (or they are the same).
fn overlap(a: &str, b: &str) -> bool {
    let contains = |outer: &str, inner: &str| {
        inner == outer
            || inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    contains(a, b) || contains(b, a)
}

/// The session a path belongs to: `/sessions/<id>/…` and `/views/<id>/…` hold session `<id>`
/// (§7.2).
pub(crate) fn session_of(path: &str) -> Option<String> {
    let mut tokens = path.strip_prefix('/')?.split('/');
    matches!(tokens.next()?, "sessions" | "views").then_some(())?;
    tokens.next().map(unescape)
}

/// `<path>:<value>`, the value following the last `:`.
fn split_last(parameter: &str, name: &str) -> Result<(String, String), ProtocolError> {
    let (path, value) = parameter
        .rsplit_once(':')
        .ok_or_else(|| invalid(format!("{name} is not <path>:<value>: {parameter:?}")))?;
    Ok((path.to_string(), value.to_string()))
}

/// The query of `GET /bs/v1/stream?instance=…&follow=…&have=…&window=…&cwd=…`.
pub(crate) fn parse_stream_query(query: &str) -> Result<StreamQuery, ProtocolError> {
    parse(query, None, false)
}

pub(crate) fn parse_read_query(
    query: &str,
    single: Option<&str>,
) -> Result<StreamQuery, ProtocolError> {
    parse(query, single, true)
}

fn parse(query: &str, single: Option<&str>, reading: bool) -> Result<StreamQuery, ProtocolError> {
    let mut parsed = StreamQuery::default();
    let mut conditions = Vec::new();
    let mut cwds = Vec::new();
    if let Some(path) = single {
        if !is_node(path) {
            return Err(invalid(format!("not a node of the tree: {path:?}")));
        }
        parsed.follow.push(Follow {
            path: path.into(),
            have: None,
            window: None,
        });
    }
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let number = || {
            value
                .parse::<u64>()
                .ok()
                .filter(|v| (1..=MAX_REV).contains(v))
                .ok_or_else(|| invalid(format!("invalid {key}: {value}")))
        };
        let size =
            || usize::try_from(number()?).map_err(|_| invalid(format!("invalid {key}: {value}")));
        match key.as_ref() {
            "instance" => {
                if value.is_empty() || parsed.instance.replace(value.into_owned()).is_some() {
                    return Err(invalid("instance is named once and not empty".into()));
                }
            }
            "follow" if single.is_none() => {
                if !is_path(&value) {
                    return Err(invalid(format!("not a path: {value:?}")));
                }
                if !is_node(&value) {
                    return Err(invalid(format!("not a node of the tree: {value:?}")));
                }
                if let Some(other) = parsed
                    .follow
                    .iter()
                    .find(|follow| overlap(&follow.path, &value))
                {
                    return Err(invalid(format!(
                        "paths overlap: {:?} and {value:?}",
                        other.path
                    )));
                }
                parsed.follow.push(Follow {
                    path: value.into_owned(),
                    have: None,
                    window: None,
                });
            }
            "profile"
                if !reading
                    && parsed.profile.is_none()
                    && matches!(value.as_ref(), "strict" | "stream" | "version") =>
            {
                parsed.profile = Some(value.into_owned())
            }
            "checkMs" if !reading && parsed.check_ms.is_none() => parsed.check_ms = Some(number()?),
            "quietMs" if !reading && parsed.quiet_ms.is_none() => parsed.quiet_ms = Some(number()?),
            "maxEvent" if !reading && parsed.max_event.is_none() => {
                let limit = size()?;
                if limit < 512 {
                    return Err(invalid("maxEvent must be at least 512".into()));
                }
                parsed.max_event = Some(limit);
            }
            "maxResponse" if reading && parsed.max_response.is_none() => {
                parsed.max_response = Some(size()?)
            }
            "have" | "window" | "hash" => conditions.push((key, value)),
            "cwd" => cwds.push(value.into_owned()),
            _ => return Err(invalid(format!("unknown stream parameter: {key}"))),
        }
    }
    if parsed.follow.is_empty() {
        return Err(invalid("a stream follows at least one path".into()));
    }
    for (key, value) in conditions {
        let (path, x) = match single {
            Some(path) => (path.to_owned(), value.into_owned()),
            None => split_last(&value, &key)?,
        };
        if key == "have" && parsed.instance.is_none() {
            return Err(invalid("have needs the instance it belongs to".into()));
        }
        let follow = followed(&mut parsed, &path, &key)?;
        let duplicate = match key.as_ref() {
            "have" => follow
                .have
                .replace(
                    x.parse()
                        .ok()
                        .filter(|n| *n <= MAX_REV)
                        .ok_or_else(|| invalid(format!("have names no version: {x}")))?,
                )
                .is_some(),
            "window" => follow
                .window
                .replace(
                    x.parse()
                        .ok()
                        .filter(|n| (1..=1 << 24).contains(n))
                        .ok_or_else(|| {
                            invalid(format!("window names no size in 1..=16777216: {x}"))
                        })?,
                )
                .is_some(),
            "hash" if branchsync_core::valid_id(&x) => {
                parsed.hashes.insert(path.clone(), x).is_some()
            }
            _ => return Err(invalid(format!("invalid hash for {path}"))),
        };
        if duplicate {
            return Err(invalid(format!("{key} named twice for {path}")));
        }
    }
    for cwd in cwds {
        if let Some(path) = single {
            let id = session_of(path).ok_or_else(|| invalid("cwd needs a session".into()))?;
            if cwd.is_empty() || parsed.cwd.insert(id, cwd).is_some() {
                return Err(invalid("cwd is named once and not empty".into()));
            }
            continue;
        }
        // The ID is percent-encoded and ends at the first `:`; the directory is the rest.
        let (id, dir) = cwd
            .split_once(':')
            .ok_or_else(|| invalid(format!("cwd is not <id>:<dir>: {cwd:?}")))?;
        let id = percent_decode(id).ok_or_else(|| {
            invalid(format!(
                "cwd names an ID that is not percent-encoded UTF-8: {cwd:?}"
            ))
        })?;
        if dir.is_empty() {
            return Err(invalid(format!("cwd names no directory: {cwd:?}")));
        }
        if !parsed
            .follow
            .iter()
            .any(|follow| session_of(&follow.path).as_deref() == Some(id.as_str()))
        {
            return Err(invalid(format!("cwd of a session not followed: {cwd:?}")));
        }
        if parsed.cwd.insert(id, dir.to_string()).is_some() {
            return Err(invalid(format!("cwd named twice: {cwd:?}")));
        }
    }
    Ok(parsed)
}

/// `text` with each `%XX` replaced by its byte; none when that is not UTF-8 or a `%` is not
/// followed by two hexadecimal digits.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            out.push(u8::from_str_radix(digits, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn followed<'a>(
    query: &'a mut StreamQuery,
    path: &str,
    name: &str,
) -> Result<&'a mut Follow, ProtocolError> {
    query
        .follow
        .iter_mut()
        .find(|follow| follow.path == path)
        .ok_or_else(|| invalid(format!("{name} of a path not followed: {path:?}")))
}

#[cfg(test)]
mod tests;
