//! Device leaves are independent projections. Never clone an ACP request or
//! concatenate a whole message just to select its tail.
use super::*;
use branchsync_core::wire::bounded;

fn prefix(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn status(tree: &Tree, session: &Node, turn: &Value, pending: usize) -> Value {
    let op = session.child("op").map(head).unwrap_or(&NULL);
    let title = session
        .child("entries")
        .and_then(|entries| entries.items().get(turn["start"].as_u64()? as usize..))
        .and_then(|entries| {
            entries.iter().rev().find_map(|entry| {
                let call = &head(entry)["call"];
                matches!(call["status"].as_str(), Some("pending" | "in_progress"))
                    .then(|| call["title"].as_str())
                    .flatten()
            })
        });
    let phase = tree
        .get("/global")
        .and_then(|n| n.field("agent"))
        .map(|agent| &agent["phase"]);
    let mut value = json!({
        "agentPhase": phase,
        "op": {
            "id": op["id"], "kind": op["kind"], "status": op["status"],
            "cancelRequested": op["cancelRequested"], "stopReason": op["stopReason"],
            "error": op["error"],
        },
        "activeToolTitle": title.map(|s| prefix(s, 256)),
        "pendingInteractions": pending,
    });
    if bounded(&value, 1024, false).is_err() {
        value["activeToolTitle"] = json!(title.map(|s| prefix(s, 48)));
    }
    if bounded(&value, 1024, false).is_err() {
        value["op"]["id"] = Value::Null;
        value["op"]["stopReason"] = Value::Null;
    }
    value
}

fn interaction(item: &Value) -> Value {
    let Some(id) = item["interactionId"].as_str() else {
        return Value::Null;
    };
    let request = &item["request"];
    let permission = item["kind"] == "permission";
    let title = request["toolCall"]["title"]
        .as_str()
        .or_else(|| request["title"].as_str())
        .unwrap_or_default();
    let summary = request["message"]
        .as_str()
        .or_else(|| request["toolCall"]["summary"].as_str())
        .unwrap_or_default();
    // Identifiers are opaque. A shortened ID could select a different option.
    let mut complete = id.len() <= 128 && title.len() <= 128 && summary.len() <= 256;
    let mut view = json!({
        "interactionId": (id.len() <= 128).then_some(id),
        "kind": if permission { "permission" } else { "elicitation" },
        "title": prefix(title, 128), "summary": prefix(summary, 256),
        "options": [], "complete": false, "actionable": false,
    });
    let mut remaining = 4096
        - bounded(&view, 4096, false)
            .expect("bounded interaction header")
            .len();
    let options = view["options"].as_array_mut().unwrap();
    for option in request["options"].as_array().into_iter().flatten() {
        let (Some(id), Some(name), Some(kind)) = (
            option["optionId"].as_str(),
            option["name"].as_str(),
            option["kind"].as_str(),
        ) else {
            complete = false;
            break;
        };
        if options.len() == 16 || id.len() > 256 || kind.len() > 32 {
            complete = false;
            break;
        }
        complete &= name.len() <= 128;
        let entry = json!({"optionId": id, "name": prefix(name, 128), "kind": kind});
        let Ok(bytes) = bounded(&entry, remaining.saturating_sub(1), false) else {
            complete = false;
            break;
        };
        remaining -= bytes.len() + 1;
        options.push(entry);
    }
    let actionable = permission && complete && !options.is_empty();
    view["complete"] = json!(complete);
    view["actionable"] = json!(actionable);
    view
}

/// Keep at most 8 KiB serialized, including space for the window metadata.
/// A requested N still selects whole trailing BranchSync segments of this leaf.
fn output(entry: &Value) -> Spec {
    let mut remaining = 8000;
    let mut chars = Vec::new();
    let chunks = entry["chunks"].as_array().into_iter().flatten().rev();
    let mut truncated = false;
    'tail: for chunk in chunks {
        let content = &chunk["content"];
        if content["type"] != "text" {
            continue;
        }
        for ch in content["text"].as_str().unwrap_or_default().chars().rev() {
            let cost = match ch {
                '"' | '\\' => 2,
                '\0'..='\x1f' => 6,
                _ => ch.len_utf8(),
            };
            if cost > remaining {
                truncated = true;
                break 'tail;
            }
            remaining -= cost;
            chars.push(ch);
        }
    }
    output_spec(
        json!({"truncated": truncated}),
        chars.into_iter().rev().collect(),
    )
}

pub(super) fn derive(tree: &Tree, id: &str, name: &str) -> Option<Spec> {
    let session = session_node(tree, id)?;
    let turn = session
        .child("turns")
        .and_then(|turns| turns.items().last());
    let pending = session.child("interactions")?;
    Some(match name {
        "status" => Spec::value(status(
            tree,
            session,
            turn.map(head).unwrap_or(&NULL),
            pending.child_names().len(),
        )),
        "interaction" => {
            let current = pending
                .child_names()
                .into_iter()
                .filter_map(|key| pending.child(key))
                .max_by_key(|node| node.srev());
            Spec::value(interaction(current.map(head).unwrap_or(&NULL)))
        }
        "output" => output(
            turn.and_then(|t| output_entry(tree, id, t))
                .map(head)
                .unwrap_or(&NULL),
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interaction_budgets_escaped_json_and_never_forwards_the_request() {
        let huge = "\0😃\"".repeat(5000);
        let option = json!({"optionId": "yes", "kind": "allow_once", "name": huge, "secret": huge});
        let value = interaction(&json!({
            "interactionId": "i", "kind": "permission",
            "request": {"toolCall": {"title": huge, "rawInput": huge}, "options": vec![option; 40]}
        }));
        assert!(bounded(&value, 4096, false).is_ok());
        assert!(value.get("request").is_none());
        assert_eq!(value["options"][0]["optionId"], "yes");
        assert_eq!(value["options"][0].as_object().unwrap().len(), 3);
        assert_eq!(value["actionable"], false);
        let ask = interaction(&json!({
            "interactionId": "ask", "kind": "elicitation",
            "request": {"message": huge, "requestedSchema": {"secret": huge}}
        }));
        assert!(bounded(&ask, 4096, false).is_ok());
        assert!(ask["summary"].as_str().unwrap().len() <= 256);
        assert!(ask.get("requestedSchema").is_none());
    }
}
