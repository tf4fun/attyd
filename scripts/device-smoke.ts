// Live #240 acceptance. The verifier reads exactly the server's SSE bytes on
// stdin. A second consumer observes the same cut to drive the permission gate.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { join } from "node:path";
import { child, params, read, sse } from "@branchsync/client";
import { globalLive, sessionLive, sessionScope, SmokeClient } from "./protocol-smoke-client.js";
import { startRustTestServer } from "./rust-test-server.js";

const verify = process.argv[2];
assert(verify, "usage: node --import tsx scripts/device-smoke.ts <C verifier>");
const cwd = process.cwd();
const server = await startRustTestServer({
  command: [process.execPath, "--import", "tsx", join(cwd, "tests/fixtures/fake-agent.ts")],
});
const origin = `http://127.0.0.1:${server.port}`;
const base = `${origin}/bs/v1`;
const desktop = new SmokeClient(origin);
const abort = new AbortController();
try {
  desktop.follow([{ scope: "global" }]);
  await desktop.until("global", r => globalLive(r)?.agent.phase === "ready" || undefined, "ready");
  const created = await desktop.run("global", { kind: "create", args: { cwd } });
  const { sessionId } = created.result as { sessionId: string };
  const scope = sessionScope(sessionId);
  desktop.follow([{ scope: "global" }, { scope }]);
  await desktop.ended(scope);
  const device = `${child("/views", sessionId)}/device`;
  const output = `${device}/output`;
  const follow = [`${device}/status`, `${device}/interaction`, output];
  const window = { [output]: 128 };
  const query = params({ follow: [output], window, profile: "stream", maxEvent: 8192 });
  const signal = AbortSignal.any([abort.signal, AbortSignal.timeout(20_000)]);
  const response = await fetch(`${base}/stream?${query}`, { signal });
  assert(response.ok && response.body);
  const proc = spawn(verify, [], { signal });
  const result = new Promise<string>((resolve, reject) => {
    let stdout = "";
    proc.stdout.on("data", chunk => stdout += chunk);
    proc.stderr.pipe(process.stderr);
    proc.stdin.on("error", reject);
    proc.on("error", reject);
    proc.on("close", code => code === 0 ? resolve(stdout) : reject(Error(`verifier exited ${code}: ${stdout}`)));
  });
  let bytes = 0;
  const observer = response.body.pipeThrough(new TransformStream<Uint8Array, Uint8Array>({
    transform(chunk, controller) {
      bytes += chunk.length;
      proc.stdin.write(chunk);
      controller.enqueue(chunk);
    },
  }));
  const observe = async () => {
    let trimmed = false;
    for await (const event of sse(observer, 8192)) {
      if (event.protocol) {
        assert.equal(event.schema, "attyd-bs-v1");
        assert.equal(event.limits?.maxEvent, 8192);
        assert.equal(event.limits.profile, "stream");
        const started = await desktop.ops.write(scope, {
          kind: "prompt", args: { prompt: [{ type: "text", text: "device-window-flow" }] },
        });
        assert.equal(started.kind, "accepted");
        await desktop.until(scope, r => Object.keys(sessionLive(r)?.interactions ?? {})[0], "permission");
        const cut = await read(base, { follow, window });
        const hash: Record<string, string> = {};
        const [status, interaction] = cut.results.map(item => {
          assert("snapshot" in item && "v" in item.snapshot.node);
          hash[item.path] = item.snapshot.hash;
          return item.snapshot.node.v;
        });
        assert.deepEqual(Object.keys(hash), follow);
        assert(status && typeof status === "object" && "pendingInteractions" in status && status.pendingInteractions === 1);
        assert(interaction && typeof interaction === "object" && "actionable" in interaction && interaction.actionable);
        assert.equal(interaction.complete, true);
        assert.equal(interaction.kind, "permission");
        assert.equal(interaction.title, "Continue device output");
        const same = await read(base, { follow, window, hash, instance: cut.instance });
        assert.equal(same.results.length, follow.length);
        for (const item of same.results) {
          assert("unchanged" in item && item.unchanged && item.hash === hash[item.path]);
        }
        // At the gate the window contains a full 4096-byte segment. A smaller
        // budget must produce one bounded overflow marker, never a partial cut.
        const small = params({ follow: [output], window, profile: "stream", maxEvent: 512 });
        const limited = await fetch(`${base}/stream?${small}`, { signal });
        assert(limited.ok && limited.body);
        let markers = 0;
        for await (const marker of sse(limited.body, 512)) {
          assert(marker.overflow?.all && marker.overflow.bytes > 512 && !marker.changes);
          markers++;
        }
        assert.equal(markers, 1);
        const { interactionId, options } = interaction;
        assert(typeof interactionId === "string" && Array.isArray(options));
        const [option] = options;
        assert(option && typeof option === "object" && "optionId" in option && typeof option.optionId === "string");
        const answered = await desktop.actions.answer(scope, interactionId, {
          outcome: { outcome: "selected", optionId: option.optionId },
        });
        assert.equal(answered.kind, "done");
        assert.equal((await desktop.ended(scope, started.op)).status, "completed");
      }
      for (const change of event.changes ?? []) {
        if ("ops" in change) trimmed ||= change.ops.some(op =>
          op.op === "trim" && op.path === "/text/text" && op.count === 4096);
      }
      const check = event.check?.find(c => c.path === output);
      if (trimmed && check) {
        const final = await read(base, { follow, window, hash: { [output]: check.hash } });
        const [status, interaction, same] = final.results;
        assert("snapshot" in status && "v" in status.snapshot.node);
        assert.equal((status.snapshot.node.v as { op: { stopReason: string } }).op.stopReason, "end_turn");
        assert("snapshot" in interaction && "v" in interaction.snapshot.node && interaction.snapshot.node.v === null);
        assert("unchanged" in same && same.unchanged && same.at === check.at && same.hash === check.hash);
        return check;
      }
    }
    throw Error("stream ended before the post-trim checkpoint");
  };
  // End stdin at a complete frame, after the observer has verified the checkpoint.
  const [stdout, check] = await Promise.all([result, observe().finally(() => proc.stdin.end())]);
  const stats = JSON.parse(stdout);
  assert.equal(stats.bytesReceived, bytes);
  assert.equal(stats.overflowCount, 0);
  assert(stats.maxWireEventBytes <= 8192);
  assert.equal(stats.peakHeapBytes, 0);
  assert(stats.peakStaticBytes + stats.stackBoundBytes <= 8192);
  assert.equal(stats.appliedVersion, check.at);
  assert.equal(stats.verifiedVersion, check.at);
  assert.equal(stats.finalHash, check.hash);
  console.log("C99 device: UTF-8 trim, maxEvent, conditional batch, permission and checkpoint OK", stdout.trim());
} finally {
  abort.abort();
  desktop.close();
  await server.close();
}
