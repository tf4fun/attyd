// The /bs/v1 tree (docs/protocol.md). Object fields not
// declared as child nodes belong to the object's own JSON.
import { child, spec, type Shape as ClientShape, type Spec } from "@branchsync/client";
import type { TextRule } from "./tree-hash";

export type Shape =
  | { readonly kind: "value"; readonly rule: TextRule }
  | { readonly kind: "object"; readonly children: ReadonlySet<string> }
  | { readonly kind: "map" }
  | { readonly kind: "list" };

type Schema = { kind: "value"; rule: TextRule }
  | { kind: "object" | "map"; fields: Record<string, Schema> }
  | { kind: "list" | "map"; item: Schema };

const value = (rule: TextRule = "none"): Schema => ({ kind: "value", rule });
const map = (item = value()): Schema => ({ kind: "map", item });
const list = (item = value()): Schema => ({ kind: "list", item });
const object = (fields: Record<string, Schema>): Schema => ({ kind: "object", fields });
const common = { op: value(), opDetail: value(), ops: list(), interactions: map(), urlFlows: map() };
const terminals = map(value("terminal"));
const entries = list(value("entry"));
const output = value("outputView");

const tree: ClientShape = { id: "attyd-bs-v1", nodes: {} };
const shapes = new Map<Spec, Shape>();

function declare(path: string, schema: Schema): void {
  const node: Spec = { kind: schema.kind };
  tree.nodes[path] = node;
  if ("fields" in schema) {
    node.children = Object.keys(schema.fields);
    shapes.set(node, schema.kind === "object" ? { kind: "object", children: new Set(node.children) } : { kind: "map" });
    for (const [key, field] of Object.entries(schema.fields)) declare(child(path, key), field);
  } else if ("item" in schema) {
    shapes.set(node, { kind: schema.kind });
    declare(child(path, "{key}"), schema.item);
  } else {
    shapes.set(node, schema);
  }
}

declare("/global", object({ ...common, sessions: map(), loadFailures: map(), diagnostics: value(), terminals }));
declare("/catalog", object({ ...common, pages: list() }));
declare("/sessions", map(object({ controls: value(), ...common, terminals, entries, prompts: list(), turns: list() })));
declare("/views", map({ kind: "map", fields: {
  device: { kind: "map", fields: { status: value(), interaction: value(), output } },
  output: { kind: "map", fields: { latest: output } },
  history: map(map({ kind: "map", fields: { output: map(output), turn: map(object({ entries })) } })),
} }));

export function shapeAt(tokens: readonly string[]): Shape | undefined {
  const node = spec(tree, tokens.reduce(child, ""));
  return node && shapes.get(node);
}
