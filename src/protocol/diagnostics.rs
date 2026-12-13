//! One in-memory stderr tail per Agent connection. Writers never queue publication work.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;

use super::documents::{Diagnostic, DiagnosticSource};
use super::feed::FeedHandle;

const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 16 * 1024;
const MAX_ENTRY: usize = 512;

#[derive(Default)]
struct Tail {
    entries: VecDeque<Diagnostic>,
    bytes: usize,
}

#[derive(Default)]
pub(crate) struct Diagnostics {
    tail: Mutex<Tail>,
    changed: Notify,
}

impl Diagnostics {
    pub(crate) fn record(&self, source: DiagnosticSource, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut end = text.len().min(MAX_ENTRY);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let entry = Diagnostic {
            source,
            text: text[..end].to_owned(),
            truncated: end < text.len(),
        };
        let mut tail = self.tail.lock().unwrap();
        while tail.entries.len() >= MAX_ENTRIES || tail.bytes + end > MAX_BYTES {
            tail.bytes -= tail.entries.pop_front().unwrap().text.len();
        }
        tail.bytes += end;
        tail.entries.push_back(entry);
        drop(tail);
        self.changed.notify_one();
    }

    // Never wait for a newline or allocate a buffer proportional to a child's line.
    pub(crate) async fn capture(&self, source: DiagnosticSource, mut pipe: impl AsyncRead + Unpin) {
        let mut buffer = vec![0; 8192];
        while let Ok(n) = pipe.read(&mut buffer).await {
            if n == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buffer[..n]);
            match source {
                DiagnosticSource::Agent => tracing::debug!(target: "attyd::agent_stderr", "{chunk}"),
                DiagnosticSource::Mcp => tracing::debug!(target: "attyd::mcp", "{chunk}"),
            }
            for line in chunk.lines() {
                self.record(source, line);
            }
        }
    }

    // Polled alongside the connection, never detached. Notify stores at most one permit.
    pub(crate) async fn publish(&self, feed: FeedHandle) {
        loop {
            self.changed.notified().await;
            let entries = self.tail.lock().unwrap().entries.clone();
            let value = serde_json::json!(entries);
            feed.publish_diagnostics(Arc::new(super::tree::Spec::value(value)));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiagnosticSource::{Agent, Mcp};

    #[tokio::test]
    async fn captures_both_pipes_and_truncates_at_utf8_boundaries() {
        let diagnostics = Diagnostics::default();
        let line = format!("first\r\n{}界", "a".repeat(511));
        diagnostics.capture(Agent, line.as_bytes()).await;
        diagnostics.capture(Mcp, &b"provider\n"[..]).await;
        let tail = diagnostics.tail.lock().unwrap();
        assert_eq!(tail.entries.len(), 3);
        assert_eq!(tail.entries[0].text, "first");
        assert_eq!(tail.entries[1].source, Agent);
        assert_eq!(tail.entries[1].text.len(), 511);
        assert!(tail.entries[1].truncated);
        assert_eq!(tail.entries[2].source, Mcp);
        assert_eq!(tail.entries[2].text, "provider");
        assert!(!tail.entries[2].truncated);
    }

    #[test]
    fn evicts_oldest_by_count_and_bytes() {
        let diagnostics = Diagnostics::default();
        for i in 0..100 {
            diagnostics.record(Agent, &i.to_string());
        }
        {
            let tail = diagnostics.tail.lock().unwrap();
            assert_eq!(tail.entries.len(), 64);
            assert_eq!(tail.entries[0].text, "36");
        }
        for i in 0..100 {
            diagnostics.record(Mcp, &format!("{i:0512}"));
        }
        let tail = diagnostics.tail.lock().unwrap();
        assert_eq!(tail.entries.len(), 32);
        assert_eq!(tail.entries[0].text, format!("{:0512}", 68));
        assert_eq!(
            tail.entries.iter().map(|e| e.text.len()).sum::<usize>(),
            16384
        );
    }
}
