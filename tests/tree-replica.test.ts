// The client's replica of the BranchSync v1 tree (design §6): how it applies a stream's events, what
// it verifies and when it asks for the whole subtree again. Hashes are those of `hashAt`, which
// rests on the primitives checked against the independent vectors (protocol-r4-hash.test.ts) and
// the shape checked against the bridge's tree (tree-shape.test.ts).
import { describe, expect, it, vi } from "vitest";
import * as digest from "../shared/digest";
import { wire } from "../shared/digest";
import {
  type Change,
  TreeReplicaSet,
  type TreeEvent,
  hashAt,
  tokensOf,
} from "../shared/tree-replica";

const PATH = "/sessions/s/entries";
const H = (path: string, value: unknown): string => wire(hashAt(tokensOf(path), value));

function entry(text: string) {
  return { kind: "message", role: "agent", chunks: [{ content: { type: "text", text } }] };
}

function snapshot(path: string, value: unknown, at: number, base: number | null = null, node?: object): Change {
  return { path, snapshot: { base, at, hash: H(path, value), node: (node ?? { v: value }) as never } };
}

function open(follow = [PATH]) {
  const set = new TreeReplicaSet();
  const { stream, url } = set.open(follow.map((path) => ({ path })));
  return { set, stream, url };
}

function event(changes: Change[], rev: number, instance?: string, check?: TreeEvent["check"]): TreeEvent {
  return { ...(instance === undefined ? {} : { instance }), rev, changes, ...(check === undefined ? {} : { check }) };
}

describe("a tree replica", () => {
  it("rejects wrong hashes after cached appends, prefix replacements, and freshly parsed snapshots", () => {
    const original = "x".repeat(32 * 1024);
    for (const replacement of [false, true]) {
      const { set, stream } = open();
      set.receive(stream, event([snapshot(PATH, [entry(original)], 1)], 1, "I"));
      const appended = original + "tail";
      set.receive(stream, event([{ path: PATH, from: 1,
        ops: [{ op: "append", path: "/0/chunks/0/content/text", text: "tail" }] }], 2));
      if (replacement) {
        set.receive(stream, { rev: 2, check: [{ path: PATH, at: 2, hash: H(PATH, [entry(appended)]) }] });
        set.receive(stream, event([{ path: PATH, from: 2,
          ops: [{ op: "set", path: "/0/chunks/0/content/text", value: `y${appended.slice(1)}` }] }], 3));
      }
      const version = replacement ? 3 : 2;
      const staleHash = H(PATH, [entry(replacement ? appended : original)]);
      expect(set.receive(stream, { rev: version, check: [{ path: PATH, at: version, hash: staleHash }] }).kind).toBe("resubscribe");
      expect(set.lastResubscribe).toMatchObject({ full: true, path: PATH });
      expect(set.get(PATH)).toBeUndefined();
    }
    const { set, stream } = open();
    const parsed = JSON.parse(JSON.stringify([entry(`y${original.slice(1)}`)])) as unknown;
    expect(set.receive(stream, event([{ path: PATH, snapshot: { base: null, at: 1,
      hash: H(PATH, [entry(original)]), node: { v: parsed } } }], 1, "I")).kind).toBe("resubscribe");
    expect(set.lastResubscribe).toMatchObject({ full: true });
  });

  it("hashes only the changed tail after several appends to a long text, then detects an edit normally", () => {
    const { set, stream } = open();
    let text = "x".repeat(1024 * 1024);
    set.receive(stream, event([snapshot(PATH, [entry(text)], 1)], 1, "I"));
    const retained = set.get(PATH)!.value;
    for (let version = 2; version <= 4; version += 1) {
      text += "日😀";
      expect(set.receive(stream, event([{ path: PATH, from: version - 1,
        ops: [{ op: "append", path: "/0/chunks/0/content/text", text: "日😀" }] }], version)).kind).toBe("applied");
    }
    const hash = H(PATH, [entry(text)]);
    const sha = vi.spyOn(digest, "sha256");
    try {
      expect(set.receive(stream, { rev: 4, check: [{ path: PATH, at: 4, hash }] }).kind).toBe("ignored");
      const bytes = sha.mock.calls.reduce((total, [input]) => total + input.length, 0);
      expect(bytes).toBeLessThan(16 * 1024);
      expect(set.get(PATH)!.verified).toBe(4);
    } finally {
      sha.mockRestore();
    }
    expect((retained as ReturnType<typeof entry>[])[0].chunks[0].content.text).toHaveLength(1024 * 1024);
    text = `y${text.slice(1)}`;
    set.receive(stream, event([{ path: PATH, from: 4,
      ops: [{ op: "set", path: "/0/chunks/0/content/text", value: text }] }], 5));
    expect(set.receive(stream, { rev: 5, check: [{ path: PATH, at: 5, hash: H(PATH, [entry(text)]) }] }).kind).toBe("ignored");
    expect(set.get(PATH)!.verified).toBe(5);
  });

  it("installs a whole snapshot, verified by its hash, at the path version it states", () => {
    const { set, stream } = open();
    const value = [entry("a")];
    const result = set.receive(stream, event([snapshot(PATH, value, 5)], 100, "I"));
    expect(result).toEqual({ kind: "applied", changed: [PATH] });
    expect(set.get(PATH)).toMatchObject({ value, version: 5, verified: 5 });
    expect(set.instance).toBe("I");
    expect(Object.isFrozen(set.get(PATH)!.value)).toBe(true);
  });

  it("drops a snapshot that does not match its hash and asks for the whole subtree", () => {
    const { set, stream } = open();
    const wrong: Change = { path: PATH, snapshot: { base: null, at: 5, hash: H(PATH, [entry("other")]), node: { v: [entry("a")] } } };
    expect(set.receive(stream, event([wrong], 100, "I"))).toEqual({ kind: "resubscribe", changed: [] });
    expect(set.get(PATH)).toBeUndefined();
    expect(set.lastResubscribe).toMatchObject({ full: true, path: PATH });
    expect(set.consecutiveFailures(PATH)).toBe(1);
    // A snapshot that verifies resets the count.
    const second = set.open([{ path: PATH }]);
    set.receive(second.stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"));
    expect(set.consecutiveFailures(PATH)).toBe(0);
  });

  it("applies ops that chain from its path version, whatever the commit's revision", () => {
    const { set, stream } = open();
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"));
    const ops: Change = { path: PATH, from: 5, ops: [{ op: "append", path: "", values: [entry("b")] }] };
    expect(set.receive(stream, event([ops], 120))).toEqual({ kind: "applied", changed: [PATH] });
    expect(set.get(PATH)).toMatchObject({ version: 120, verified: 5 });
    expect(set.get(PATH)!.value).toEqual([entry("a"), entry("b")]);
    const next: Change = { path: PATH, from: 120, ops: [{ op: "set", path: "/0/role", value: "user" }] };
    set.receive(stream, event([next], 130));
    expect((set.get(PATH)!.value as { role: string }[])[0].role).toBe("user");
  });

  it("ignores a repeat and takes any other mismatch for a gap", () => {
    const { set, stream } = open();
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"));
    const ops: Change = { path: PATH, from: 5, ops: [{ op: "append", path: "", values: [entry("b")] }] };
    set.receive(stream, event([ops], 120));
    expect(set.receive(stream, event([ops], 120))).toEqual({ kind: "ignored", changed: [] });
    const gap: Change = { path: PATH, from: 7, ops: [{ op: "append", path: "", values: [entry("c")] }] };
    expect(set.receive(stream, event([gap], 130))).toEqual({ kind: "resubscribe", changed: [] });
    expect(set.lastResubscribe).toMatchObject({ full: false });
    expect(set.get(PATH)).toMatchObject({ version: 120 });
  });

  it("treats an op that does not apply as a gap and leaves the replica as it was", () => {
    const { set, stream } = open();
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"));
    const bad: Change = { path: PATH, from: 5, ops: [{ op: "set", path: "/9/role", value: "x" }] };
    expect(set.receive(stream, event([bad], 110)).kind).toBe("resubscribe");
    expect(set.get(PATH)).toMatchObject({ version: 5 });
  });

  it("applies the changes of one event together or not at all", () => {
    const { set, stream } = open([PATH, "/global"]);
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5), snapshot("/global", { agent: 1 }, 3)].slice(0, 1), 100, "I"));
    const good: Change = { path: PATH, from: 5, ops: [{ op: "append", path: "", values: [entry("b")] }] };
    const bad: Change = { path: "/global", from: 99, ops: [] };
    expect(set.receive(stream, event([good, bad], 110)).kind).toBe("resubscribe");
    expect(set.get(PATH)).toMatchObject({ version: 5 });
  });

  it("installs a differential snapshot onto what it holds, keeping what the structure names", () => {
    const { set, stream } = open();
    const before = [entry("a"), entry("b"), entry("c")];
    set.receive(stream, event([snapshot(PATH, before, 5)], 100, "I"));
    const after = [entry("a"), entry("B"), entry("c"), entry("d")];
    const node = { l: 4, c: { "1": { v: entry("B") }, "3": { v: entry("d") } } };
    const result = set.receive(stream, event([snapshot(PATH, after, 9, 5, node)], 200));
    expect(result.kind).toBe("applied");
    expect(set.get(PATH)).toMatchObject({ value: after, version: 9 });
    // The unchanged items are the very objects held.
    expect((set.get(PATH)!.value as unknown[])[0]).toBe(before[0]);
  });

  it("installs an object with its own fields, its children's names and the changed ones", () => {
    const path = "/sessions/s";
    const session = (title: string, entries: unknown[]) => ({
      sessionId: "s", title, controls: { modes: null }, entries, prompts: [], turns: [],
    });
    const { set, stream } = open([path]);
    set.receive(stream, event([snapshot(path, session("t", [entry("a")]), 4)], 50, "I"));
    const next = session("u", [entry("a")]);
    const node = { o: { sessionId: "s", title: "u" }, k: ["controls", "entries", "prompts", "turns"], c: {} };
    expect(set.receive(stream, event([snapshot(path, next, 8, 4, node)], 60)).kind).toBe("applied");
    expect(set.get(path)!.value).toEqual(next);
  });

  it("drops a child the structure no longer names", () => {
    const path = "/sessions/s";
    const withEntries = { sessionId: "s", controls: null, entries: [], prompts: [], turns: [] };
    const without = { sessionId: "s", controls: null, prompts: [] };
    const { set, stream } = open([path]);
    set.receive(stream, event([snapshot(path, withEntries, 4)], 50, "I"));
    const node = { o: { sessionId: "s" }, k: ["controls", "prompts"], c: {} };
    expect(set.receive(stream, event([snapshot(path, without, 8, 4, node)], 60)).kind).toBe("applied");
    expect(set.get(path)!.value).toEqual(without);
  });

  it("keeps what it holds for a snapshot that says nothing changed, and refuses one that builds on another version", () => {
    const { set, stream } = open();
    const value = [entry("a")];
    set.receive(stream, event([snapshot(PATH, value, 5)], 100, "I"));
    const held = set.get(PATH)!.value;
    // Nothing to install, but the path is aligned with the stream again: its listeners are told.
    expect(set.receive(stream, event([snapshot(PATH, value, 5, 5, { same: true })], 101))).toEqual({
      kind: "applied",
      changed: [PATH],
    });
    expect(set.get(PATH)!.value).toBe(held);
    const stale = snapshot(PATH, [entry("a"), entry("x")], 9, 4, { l: 2, c: { "1": { v: entry("x") } } });
    expect(set.receive(stream, event([stale], 102)).kind).toBe("resubscribe");
    expect(set.lastResubscribe).toMatchObject({ full: false });
  });

  for (const form of ["whole", "unchanged", "older-base differential"] as const) {
    it(`verifies a same-version ${form} snapshot without installing it again`, () => {
      const { set, stream } = open();
      set.receive(stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"));
      set.receive(stream, event([{ path: PATH, from: 5,
        ops: [{ op: "append", path: "", values: [entry("b")] }] }], 120));
      const held = set.get(PATH)!.value;
      expect(set.get(PATH)).toMatchObject({ version: 120, verified: 5 });
      const current = [entry("a"), entry("b")];
      const base = form === "whole" ? null : form === "unchanged" ? 120 : 5;
      const node = form === "whole" ? { v: current }
        : form === "unchanged" ? { same: true }
          : { l: 2, c: { "1": { v: current[1] } } };
      const resumed = set.open([{ path: PATH }]);
      const repeated = snapshot(PATH, current, 120, base, node);

      expect(set.receive(resumed.stream, event([repeated], 130, "I"))).toEqual({
        kind: "applied", changed: [PATH],
      });
      expect(set.get(PATH)).toMatchObject({ version: 120, verified: 120 });
      expect(set.get(PATH)!.value).toBe(held);
      // Even a delayed differential from the old base confirms what is already held;
      // receiving it twice must neither replace that value nor append the entry twice.
      set.receive(resumed.stream, event([repeated], 130));
      expect(set.get(PATH)!.value).toBe(held);
      expect(set.get(PATH)!.value).toEqual(current);
    });

    it(`asks for the whole path when a same-version ${form} snapshot has a different hash`, () => {
      const { set, stream } = open();
      const current = [entry("a"), entry("b")];
      set.receive(stream, event([snapshot(PATH, current, 120)], 130, "I"));
      const base = form === "whole" ? null : form === "unchanged" ? 120 : 5;
      const node = form === "whole" ? { v: current }
        : form === "unchanged" ? { same: true }
          : { l: 2, c: { "1": { v: current[1] } } };
      const resumed = set.open([{ path: PATH }]);
      const wrong = snapshot(PATH, [entry("a"), entry("different")], 120, base, node);

      expect(set.receive(resumed.stream, event([wrong], 130, "I"))).toEqual({
        kind: "resubscribe", changed: [],
      });
      expect(set.lastResubscribe).toMatchObject({ full: true, path: PATH });
      expect(set.get(PATH)).toBeUndefined();
      expect(new URL(set.open([{ path: PATH }]).url, "http://x").searchParams.has("have")).toBe(false);
    });
  }

  it("keeps a newer verified replica when an older snapshot carries a different hash", () => {
    const { set, stream } = open();
    set.receive(stream, event([snapshot(PATH, [entry("current")], 9)], 100, "I"));
    const held = set.get(PATH)!;
    const older = [entry("old")];
    for (const change of [
      snapshot(PATH, older, 5),
      snapshot(PATH, older, 5, 3, { l: 1, c: { "0": { v: older[0] } } }),
    ]) {
      expect(set.receive(stream, event([change], 101)).kind).not.toBe("resubscribe");
      expect(set.get(PATH)).toBe(held);
      expect(set.get(PATH)).toMatchObject({ version: 9, verified: 9 });
    }
  });

  it("checks the hash at the version it holds, ignores an older check and takes a later one for a missed change", () => {
    const { set, stream } = open();
    const value = [entry("a")];
    set.receive(stream, event([snapshot(PATH, value, 5)], 100, "I"));
    const ops: Change = { path: PATH, from: 5, ops: [{ op: "append", path: "", values: [entry("b")] }] };
    set.receive(stream, event([ops], 120));
    const both = [entry("a"), entry("b")];
    expect(set.receive(stream, { rev: 121, check: [{ path: PATH, at: 120, hash: H(PATH, both) }] }).kind).toBe("ignored");
    expect(set.get(PATH)).toMatchObject({ version: 120, verified: 120 });
    expect(set.receive(stream, { rev: 121, check: [{ path: PATH, at: 5, hash: "old" }] }).kind).toBe("ignored");
    const missed = set.receive(stream, { rev: 140, check: [{ path: PATH, at: 130, hash: "x" }] });
    expect(missed.kind).toBe("resubscribe");
    expect(set.lastResubscribe).toMatchObject({ full: false });
  });

  it("drops a path whose hash disagrees with the checkpoint and asks for the whole subtree", () => {
    const { set, stream } = open();
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"));
    expect(set.receive(stream, { rev: 101, check: [{ path: PATH, at: 5, hash: H(PATH, [entry("other")]) }] }).kind).toBe("resubscribe");
    expect(set.lastResubscribe).toMatchObject({ full: true, path: PATH });
    expect(set.get(PATH)).toBeUndefined();
    // The next stream asks for it without a version.
    const { url } = set.open([{ path: PATH }]);
    expect(new URL(url, "http://x").searchParams.getAll("have")).toEqual([]);
  });

  it("drops everything it holds of another instance", () => {
    const { set, stream } = open([PATH, "/global"]);
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5), snapshot("/global", { n: 1 }, 2)], 100, "OLD"));
    const second = set.open([{ path: PATH }, { path: "/global" }]);
    expect(new URL(second.url, "http://x").searchParams.get("instance")).toBe("OLD");
    set.receive(second.stream, event([snapshot(PATH, [entry("z")], 1), snapshot("/global", { n: 2 }, 1)], 3, "NEW"));
    expect(set.instance).toBe("NEW");
    expect(set.get(PATH)).toMatchObject({ value: [entry("z")], version: 1 });
  });

  it("adopts a new instance even when its first event cannot be applied", () => {
    const { set, stream } = open();
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5)], 100, "OLD"));
    const second = set.open([{ path: PATH }]);
    const broken: Change = { path: PATH, from: 5, ops: [] };
    expect(set.receive(second.stream, event([broken], 7, "NEW")).kind).toBe("resubscribe");
    expect(set.instance).toBe("NEW");
    expect(set.get(PATH)).toBeUndefined();
  });

  it("ends a path: it is dropped, and why is kept until it is followed again", () => {
    const { set, stream } = open([PATH]);
    set.receive(stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"));
    const end: Change = { path: PATH, end: { final: false, reason: "deleted" } };
    expect(set.receive(stream, event([end], 101))).toEqual({ kind: "applied", changed: [PATH] });
    expect(set.get(PATH)).toBeUndefined();
    expect(set.endOf(PATH)).toEqual({ final: false, reason: "deleted" });
    // The session comes back: the subscription stayed.
    set.receive(stream, event([snapshot(PATH, [], 9)], 120));
    expect(set.get(PATH)).toMatchObject({ version: 9 });
    expect(set.endOf(PATH)).toBeUndefined();
  });

  it("keeps a fixed view ended on the same stream until explicitly followed again", () => {
    const path = "/views/s/history/I/1/output/0";
    const set = new TreeReplicaSet();
    const { stream } = set.open([{ path }]);
    set.receive(stream, event([{ path, end: { reason: "absent", final: true } }], 1, "I"));
    const next = event([snapshot(path, { text: "later" }, 2)], 2);
    expect(set.receive(stream, next).kind).toBe("ignored");
    expect(set.endOf(path)?.final).toBe(true);
    expect(set.receive(set.open([{ path }]).stream, next).kind).toBe("applied");
  });

  it("lets nothing of a replaced stream or of a path not followed through", () => {
    const first = open([PATH]);
    const second = first.set.open([{ path: PATH }]);
    expect(first.set.receive(first.stream, event([snapshot(PATH, [entry("a")], 5)], 100, "I"))).toEqual({ kind: "ignored", changed: [] });
    expect(first.set.receive(second.stream, event([snapshot("/global", { n: 1 }, 5)], 100, "I"))).toEqual({ kind: "ignored", changed: [] });
    expect(first.set.get(PATH)).toBeUndefined();
  });

  it("asks for what it follows, from what it holds, and for a session's load with its directory", () => {
    const set = new TreeReplicaSet();
    const one = set.open([{ path: "/global" }, { path: "/sessions/a b/op", cwd: "/work/x:y" }]);
    const first = new URL(one.url, "http://x");
    expect(first.pathname).toBe("/bs/v1/stream");
    expect(first.searchParams.getAll("follow")).toEqual(["/global", "/sessions/a b/op"]);
    expect(first.searchParams.get("instance")).toBeNull();
    expect(first.searchParams.getAll("cwd")).toEqual(["a%20b:/work/x:y"]);

    set.receive(one.stream, event([snapshot("/global", { n: 1 }, 7)], 9, "I"));
    const second = new URL(set.open([{ path: "/global" }]).url, "http://x");
    expect(second.searchParams.get("instance")).toBe("I");
    expect(second.searchParams.getAll("have")).toEqual(["/global:7"]);
  });

  it("keeps a few replicas of paths it no longer follows", () => {
    const set = new TreeReplicaSet();
    let stream = set.open([{ path: "/global" }]).stream;
    set.receive(stream, event([snapshot("/global", { n: 1 }, 1)], 2, "I"));
    for (let n = 0; n < 6; n += 1) {
      stream = set.open([{ path: `/sessions/s${n}/op` }]).stream;
      set.receive(stream, event([snapshot(`/sessions/s${n}/op`, { id: "x" }, n + 1)], n + 3));
    }
    expect(set.get("/global")).toBeUndefined();
    expect(set.get("/sessions/s5/op")).toBeDefined();
  });
});
