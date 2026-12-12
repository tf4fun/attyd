import { child, get, tokens, type Json } from "@branchsync/client";
import type { Op } from "./protocol";

export class PatchError extends Error {
  override name = "PatchError";
}

/** Legacy pointers treat a bare '~' literally. */
export function tokensOf(path: string): string[] {
  return tokens(path.replace(/~(?![01])/g, "~0"));
}

// /api/v2 counts terminal output in UTF-16 units, not UTF-8 bytes. Array
// edits also keep the identities of unchanged items for the replica's hashes.
function change(value: unknown, op: Op): unknown {
  switch (op.op) {
    case "set":
      return op.value;
    case "remove":
      throw new PatchError("cannot remove the root");
    case "trim":
      if (typeof value !== "string" && !Array.isArray(value)) throw new PatchError("trim needs a string or an array");
      if (!Number.isInteger(op.count) || op.count < 0 || op.count > value.length) {
        throw new PatchError(`cannot trim ${op.count} of ${value.length}`);
      }
      return value.slice(op.count);
    case "append":
      if ("values" in op) {
        if (!Array.isArray(value) || !Array.isArray(op.values)) throw new PatchError("append of values needs an array");
        return [...value, ...op.values];
      }
      if (typeof value !== "string" || typeof op.text !== "string") throw new PatchError("append of text needs a string");
      // An append can complete a surrogate pair split across two updates.
      return value + op.text;
    default:
      throw new PatchError("unknown op");
  }
}

// Copy just the path: patching a whole document with structuredClone would
// invalidate the cached hashes of every sibling on each streamed token.
function applyOp(root: unknown, op: Op): unknown {
  const path = tokensOf(op.path);
  function edit(node: unknown, depth: number): unknown {
    if (depth === path.length) return change(node, op);
    const key = path[depth];
    const last = depth + 1 === path.length;
    if (last && op.op === "set" && node !== null && typeof node === "object" && !Array.isArray(node)) {
      return { ...node, [key]: op.value };
    }
    const previous = get(node as Json, child("", key));
    if (Array.isArray(node)) {
      const copy = node.slice();
      if (last && op.op === "remove") copy.splice(Number(key), 1);
      else copy[Number(key)] = edit(previous, depth + 1);
      return copy;
    }
    const copy = { ...(node as Record<string, unknown>) };
    if (last && op.op === "remove") delete copy[key];
    else copy[key] = edit(previous, depth + 1);
    return copy;
  }
  return edit(root, 0);
}

/** Apply in order without modifying the held document. */
export function applyOps(live: unknown, ops: readonly Op[]): unknown {
  try {
    return ops.reduce(applyOp, live);
  } catch (error) {
    if (error instanceof PatchError) throw error;
    throw new PatchError(error instanceof Error ? error.message : "invalid op");
  }
}
