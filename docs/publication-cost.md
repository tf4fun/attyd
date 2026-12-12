# BranchSync publication cost (#181)

`protocol::feed::perf_tests::publication_scaling` runs 15 consecutive 4 KiB
appends to the final answer. Each sample starts after reduction, includes
`Feed::commit_at` and draining all SSE frames, and excludes HTTP transport.
The fixed clock prevents checkpoints. Each idle session holds 16 questions
and answers. Followers are caught up and follow `/sessions/s0` without a
window. The table reports the median-time sample, including its thread-local
allocation requests (not RSS) and number of event encodings. Timings are
observations, not thresholds.

`protocol::timeline_doc::tests::large_attachment_shares_storage` measures
publication alone, with a 1,048,576-byte image data string already in the
timeline. The extra retained copy count compares the addresses of the
timeline and indexed blocks. Hashing scratch space is included in allocation
traffic, not in retained payload bytes.

## Results

Pi 4, aarch64 Linux, rustc 1.99.0, unoptimized test profile, two test
threads. Left: `63977ba` with probes only. Right: the incremental publisher.

| Sample | Median µs | Requested bytes | Allocation calls | Encodes |
| --- | ---: | ---: | ---: | ---: |
| 1 turn, no followers | 5,751 → 6,733 | 127,555 → 111,927 | 1,100 → 967 | 0 → 0 |
| +64 idle sessions | 174,272 → 8,457 | 3,768,077 → 196,719 | 67,258 → 1,829 | 0 → 0 |
| 500 turns, no followers | 86,722 → 4,976 | 1,315,601 → 107,681 | 26,368 → 967 | 0 → 0 |
| 1 follower | 6,442 → 9,739 | 154,376 → 135,874 | 1,116 → 991 | 2 → 1 |
| 32 followers | 40,341 → 6,152 | 716,691 → 152,292 | 1,612 → 1,115 | 64 → 1 |
| 1 MiB image | — | 4,196,604 → 2,569 | 72 → 69 | — |

The index retained one extra image payload before and zero after (2 MiB →
1 MiB of payload across the two layers). Small timings are noisy on this
shared machine: the single-follower and short unfollowed samples took longer
in this run. Do not infer that adding followers makes a commit faster.
The allocation and encode gates check scaling independently of timing.

The first edit splits the list and seeds a SHA-256 state for its prefix.
Subsequent tail edits share that state; structural edits rebuild the list.
Session membership and map hashes still involve the held IDs. Independent
idle sessions reuse whole subtrees; scopes linked by occupation, requests or
flows are conservatively rechecked. Each subscriber retains its own delivery,
coalescing and pacing state. Only matching queued cuts share the commit frame.

## Reproduction

Use the test profile on the same machine, with `ATTYD_SKIP_WEB_BUILD=1
RUST_TEST_THREADS=2 cargo test protocol:: -- --nocapture`. Look for
`publication idle=` and `attachment bytes=`. To measure the old path from
the PR checkout, apply just the probes to a disposable baseline worktree:

```sh
base=$(mktemp -d)
git worktree add --detach "$base" 63977ba
python3 - "$base" <<'PY'
from pathlib import Path
import sys

root = Path("src/protocol")
base = Path(sys.argv[1]) / root
def insert(file, before, code):
    p = base / file
    text = p.read_text()
    assert text.count(before) == 1
    p.write_text(text.replace(before, code + before))

feed = (root / "feed/perf_tests.rs").read_text()
probe = feed[feed.index("#[test]"):feed.index("// BEGIN BENCH FEED ADAPTER")]
probe = probe[:probe.index("                let mut first")] + """
                for &id in &ids {
                    black_box(feed.next_tree(id).unwrap().frame(&limits));
                }
""" + probe[probe.index("                start.elapsed()"):]
probe = probe.replace("let ids: Vec<_>", "let limits = query.limits(); let ids: Vec<_>")
insert("feed/perf_tests.rs", "// BEGIN BENCH FEED ADAPTER", probe)
tests = (root / "timeline_doc/tests.rs").read_text()
probe = tests.split("fn large_attachment_shares_storage()", 1)[1].split("\n}", 1)[0]
with (base / "timeline_doc/tests.rs").open("a") as f:
    f.write("\n#[test]\nfn large_attachment_shares_storage()" + probe + "\n}\n")
insert("tree_stream/wire.rs", "impl Event {", """
#[cfg(test)]
thread_local! { pub(crate) static ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
""")
insert("tree_stream/wire.rs", "        match bounded(&frame,", """
        #[cfg(test)]
        ENCODINGS.with(|n| n.set(n.get()+1));
""")
insert("tree_stream/subscriber.rs", "            branchsync_core::wire::bounded", """
            #[cfg(test)]
            super::wire::ENCODINGS.with(|n| n.set(n.get()+1));
""")
PY
(cd "$base" && ATTYD_SKIP_WEB_BUILD=1 RUST_TEST_THREADS=2 cargo test protocol:: -- --nocapture)
```

Both new gates are expected to fail on `63977ba` after printing the samples.
Remove the disposable worktree when finished.
