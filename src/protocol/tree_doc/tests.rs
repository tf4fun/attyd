//! The revision 4 tree projection (docs/protocol.md). Expected values
//! are written from the design's shapes, not computed by the projection.
use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::protocol::documents::{AgentLaunch, AgentPhase, Scope};
use crate::protocol::tree::Tree;

fn agent() -> AgentInfo {
    AgentInfo {
        phase: AgentPhase::Ready,
        error: None,
        launch: AgentLaunch::default(),
        initialize: None,
        authenticated_method_id: None,
    }
}

fn registry() -> SessionRegistry {
    let mut registry = SessionRegistry::new("epoch");
    registry
        .open_new("epoch", "s", "/work", json!({ "sessionId": "s" }))
        .unwrap();
    registry
}

fn tree_of(registry: &SessionRegistry) -> Tree {
    let mut tree = Tree::new("i");
    tree.commit(project_tree(registry, &agent(), 1));
    tree
}

fn at(tree: &Tree, path: &str) -> Value {
    tree.get(path).unwrap_or_else(|| panic!("{path} is published")).to_value()
}

#[test]
fn global_is_the_agent_with_its_nodes() {
    let tree = tree_of(&registry());
    let global = at(&tree, "/global");
    assert_eq!(global["agent"]["phase"], "ready");
    assert_eq!(
        global["sessions"],
        json!({ "s": {
            "sessionId": "s", "cwd": "/work", "title": null, "activityRev": 1,
            "op": { "kind": "open", "status": "completed" },
            "pending": { "interactions": 0, "urlFlows": 0 },
        } })
    );
    assert_eq!(global["terminals"], json!({}));
    assert_eq!(global["interactions"], json!({}));
    assert_eq!(global["urlFlows"], json!({}));
    assert_eq!(global["loadFailures"], json!({}));
}

#[test]
fn a_session_is_one_node_under_sessions() {
    let mut registry = registry();
    let mut tree = tree_of(&registry);
    let before = tree.get("/global/sessions/s").unwrap().rev();
    registry
        .update_control_state(
            "epoch",
            "s",
            json!({ "sessionUpdate": "session_info_update", "title": "Titled" }),
        )
        .unwrap();
    tree.commit(project_tree(&registry, &agent(), 1));
    assert!(tree.get("/global/sessions/s").unwrap().rev() > before);
    assert_eq!(at(&tree, "/global/sessions/s")["title"], "Titled");
    assert_eq!(tree.get("/catalog").unwrap().srev(), 1);
}

#[test]
fn catalog_is_the_revision_and_its_pages() {
    let tree = tree_of(&registry());
    let catalog = at(&tree, "/catalog");
    assert_eq!(catalog["revision"], "1");
    assert_eq!(catalog["pages"], json!([]));
    assert_eq!(catalog["op"]["kind"], "none");
}

fn failed(registry: &mut SessionRegistry, error: ProtocolError) {
    registry
        .install_operation(&Scope::Global, OperationKind::Logout, json!({ "secret": "input" }))
        .unwrap();
    registry.fail_scope_operation(&Scope::Global, OperationKind::Logout, error);
}

#[test]
fn prompt_head_reports_the_actual_stop_reason() {
    let (mut op, _) = project::shown_operation(&registry(), &Scope::Session("s".into())).unwrap();
    op.kind = OperationKind::Prompt;
    for reason in ["end_turn", "max_tokens", "cancelled"] {
        op.result = Some(json!({"stopReason": reason}));
        assert_eq!(split_operation(&op).0.stop_reason.as_deref(), Some(reason));
    }
    op.status = OperationStatus::Cancelled;
    op.result = None;
    assert_eq!(split_operation(&op).0.stop_reason.as_deref(), Some("cancelled"));
}

#[test]
fn the_operation_head_holds_no_input_result_or_error_body() {
    let mut registry = registry();
    failed(&mut registry, ProtocolError::new(ErrorCode::Unavailable, "no connection"));
    let tree = tree_of(&registry);
    let head = at(&tree, "/global/op");
    assert_eq!(head["kind"], "logout");
    assert_eq!(head["status"], "failed");
    assert_eq!(head["stopReason"], "error");
    assert_eq!(head["cancelRequested"], false);
    assert_eq!(head["error"], json!({ "code": "unavailable" }));
    for body in ["input", "result", "message", "data"] {
        assert!(head.get(body).is_none(), "{body} is in opDetail");
    }
    assert_eq!(
        at(&tree, "/global/opDetail"),
        json!({
            "input": { "secret": "input" },
            "error": { "code": "unavailable", "message": "no connection" },
        })
    );
}

#[test]
fn an_agent_error_summary_carries_the_acp_code_and_not_its_message_or_data() {
    let big = "x".repeat(1 << 20);
    let mut registry = registry();
    failed(
        &mut registry,
        ProtocolError::agent(&json!({ "code": -32000, "message": big, "data": { "big": big } })),
    );
    let tree = tree_of(&registry);
    assert_eq!(
        at(&tree, "/global/op")["error"],
        json!({ "code": "agent_error", "agentCode": -32000 })
    );
    assert!(serde_json::to_string(&at(&tree, "/global/op")).unwrap().len() < 512);
    assert_eq!(at(&tree, "/global/opDetail")["error"]["message"], Value::String(big));
}

#[test]
fn an_error_that_is_not_the_agents_has_no_agent_code() {
    let summary = ErrorSummary::of(&ProtocolError {
        code: ErrorCode::Unavailable,
        message: "m".into(),
        data: Some(json!({ "code": 5 })),
    });
    assert_eq!(summary.agent_code, None);
}

#[test]
fn the_detail_changes_with_the_operation_and_the_head_with_its_status() {
    let mut registry = registry();
    let mut tree = tree_of(&registry);
    registry
        .install_operation(&Scope::Global, OperationKind::Logout, json!({}))
        .unwrap();
    tree.commit(project_tree(&registry, &agent(), 1));
    let running = tree.rev();
    assert_eq!(tree.get("/global/op").unwrap().rev(), running);
    assert_eq!(tree.get("/global/opDetail").unwrap().rev(), running);
    registry.complete_scope_operation(&Scope::Global, OperationKind::Logout, json!({}));
    tree.commit(project_tree(&registry, &agent(), 1));
    assert!(tree.get("/global/op").unwrap().rev() > running);
}

// --- /sessions/<id> -----------------------------------------------------------------

#[test]
fn a_held_session_is_published_with_identity_controls_and_nodes() {
    let tree = tree_of(&registry());
    let session = at(&tree, "/sessions/s");
    assert_eq!(session["sessionId"], "s");
    assert_eq!(session["cwd"], "/work");
    assert_eq!(session["closing"], false);
    assert_eq!(session["controls"]["commands"], json!([]));
    assert_eq!(session["op"]["kind"], "open");
    assert_eq!(session["opDetail"]["input"], json!({}));
    assert_eq!(session["terminals"], json!({}));
    assert_eq!(session["interactions"], json!({}));
    assert_eq!(session["urlFlows"], json!({}));
}

#[test]
fn a_controls_change_moves_only_the_controls_node() {
    let mut registry = registry();
    let mut tree = tree_of(&registry);
    registry
        .update_control_state(
            "epoch",
            "s",
            json!({ "sessionUpdate": "session_info_update", "title": "Titled" }),
        )
        .unwrap();
    let rev = tree.commit(project_tree(&registry, &agent(), 1)).unwrap();
    assert_eq!(tree.get("/sessions/s/controls").unwrap().rev(), rev);
    assert_eq!(tree.get("/sessions/s").unwrap().rev(), 1);
    assert_eq!(tree.get("/sessions/s/op").unwrap().rev(), 1);
    // The title is also in the summary global shows.
    assert_eq!(tree.get("/global/sessions/s").unwrap().rev(), rev);
}

#[test]
fn a_session_the_bridge_does_not_hold_is_not_published() {
    let registry = registry();
    assert!(session(&registry, "t").is_none());
    assert!(tree_of(&registry).get("/sessions/t").is_none());
}

#[test]
fn a_session_an_operation_occupies_shows_that_operation() {
    let mut registry = registry();
    registry
        .install_operation(&Scope::Global, OperationKind::Delete, json!({ "sessionId": "s" }))
        .unwrap();
    let tree = tree_of(&registry);
    let op = at(&tree, "/sessions/s/op");
    assert_eq!(op["scope"], "global");
    assert_eq!(op["kind"], "delete");
}

// --- entries and prompts ------------------------------------------------------------

fn chunk(registry: &mut SessionRegistry, id: &str, text: &str) {
    registry
        .append_session_update(
            "s",
            json!({ "sessionUpdate": "agent_message_chunk", "messageId": id,
                    "content": { "type": "text", "text": text } }),
        )
        .unwrap();
}

#[test]
fn entries_are_a_flat_list_of_the_published_entries_with_the_history() {
    let mut registry = registry();
    chunk(&mut registry, "m", "hi");
    let tree = tree_of(&registry);
    let session = at(&tree, "/sessions/s");
    assert_eq!(session["history"], "complete");
    assert_eq!(session["entries"][0]["kind"], "message");
    assert_eq!(session["entries"][0]["chunks"][0]["content"]["text"], "hi");
    assert_eq!(session["prompts"], json!([]));
    assert_eq!(tree.get("/sessions/s/entries/0").unwrap().to_value(), session["entries"][0]);
}

#[test]
fn an_unknown_history_has_no_entries_and_no_history() {
    let mut registry = registry();
    registry.register_cold("s");
    let session = at(&tree_of(&registry), "/sessions/s");
    assert!(session.get("history").is_none());
    assert!(session.get("entries").is_none());
    assert_eq!(session["prompts"], json!([]));
}

#[test]
fn an_empty_known_history_has_empty_entries_and_prompts() {
    let session = at(&tree_of(&registry()), "/sessions/s");
    assert_eq!(session["history"], "complete");
    assert_eq!(session["entries"], json!([]));
    assert_eq!(session["prompts"], json!([]));
}

#[test]
fn history_prompts_and_their_outcomes_are_published() {
    let mut registry = registry();
    let state = &mut registry.sessions.get_mut("s").unwrap().state;
    state.history = Some(super::super::timeline::History::Partial);
    let timeline = Arc::make_mut(state.timeline.as_mut().unwrap());
    timeline.begin_prompt(&[text_block("hi")]);
    timeline.end_prompt(PromptEnd::Response(json!({ "stopReason": "end_turn" })));
    timeline.begin_prompt(&[text_block("again")]);
    timeline.end_prompt(PromptEnd::Interrupted(true));
    let session = at(&tree_of(&registry), "/sessions/s");
    assert_eq!(session["history"], "partial");
    assert_eq!(session["entries"].as_array().unwrap().len(), 2);
    assert_eq!(session["prompts"], json!([
        { "entry": 0, "end": { "response": { "stopReason": "end_turn" } } },
        { "entry": 1, "end": { "interrupted": true } },
    ]));
}

#[test]
fn turn_heads_and_prompts_that_did_not_change_keep_the_value_they_were_published_as() {
    let mut registry = registry();
    for n in 0..3 {
        let timeline = Arc::make_mut(registry.sessions.get_mut("s").unwrap().state.timeline.as_mut().unwrap());
        timeline.begin_prompt(&[json!({ "type": "text", "text": format!("q{n}") })]);
        chunk(&mut registry, &format!("a{n}"), "answer");
        let timeline = Arc::make_mut(registry.sessions.get_mut("s").unwrap().state.timeline.as_mut().unwrap());
        timeline.end_prompt(PromptEnd::Response(json!({ "stopReason": "end_turn" })));
    }
    let mut projector = Projector::default();
    let mut tree = Tree::new("i");
    tree.commit(projector.project(&registry, &agent(), 1, tree.rev() + 1));
    let shared = |tree: &Tree, path: &str| tree.get(path).unwrap().value_arc().unwrap();
    let before: Vec<_> = ["/sessions/s/turns/0", "/sessions/s/turns/1", "/sessions/s/prompts/0", "/sessions/s/prompts/1"]
        .iter()
        .map(|path| shared(&tree, path))
        .collect();
    // The last turn grows; the others are untouched, and nothing is serialized again for them.
    chunk(&mut registry, "a2", " more");
    tree.commit(projector.project(&registry, &agent(), 1, tree.rev() + 1)).unwrap();
    for (path, held) in ["/sessions/s/turns/0", "/sessions/s/turns/1", "/sessions/s/prompts/0", "/sessions/s/prompts/1"]
        .iter()
        .zip(&before)
    {
        assert!(Arc::ptr_eq(&shared(&tree, path), held), "{path} keeps its value");
    }
}

#[test]
fn operation_records_keep_published_values_until_their_status_changes_even_when_the_log_shifts() {
    let mut projector = Projector::default();
    let registry = registry();
    let (mut operation, _) = project::shown_operation(&registry, &Scope::Global).unwrap();
    projector.observe("global", &operation, 1);
    for index in 0..OP_LOG {
        operation.id = format!("op-{index}");
        operation.status = OperationStatus::Running;
        projector.observe("global", &operation, index as u64 + 2);
    }
    let published = |projector: &Projector| {
        let Spec::List(items) = projector.ops("global") else { unreachable!() };
        items.into_iter().map(|item| match item { Spec::Value(value, _) => value, _ => unreachable!() }).collect::<Vec<_>>()
    };
    let before = published(&projector);
    projector.observe("global", &operation, 100);
    assert!(published(&projector).iter().zip(&before).all(|(new, old)| Arc::ptr_eq(new, old)));
    operation.status = OperationStatus::Completed;
    projector.observe("global", &operation, 101);
    let ended = published(&projector);
    assert_eq!(before.last().unwrap()["status"], "running");
    assert_eq!(ended.last().unwrap()["status"], "completed");
    assert!(ended[..OP_LOG - 1].iter().zip(&before).all(|(new, old)| Arc::ptr_eq(new, old)));
    operation.id = "next".into();
    projector.observe("global", &operation, 102);
    assert!(published(&projector)[..OP_LOG - 1].iter().zip(&ended[1..]).all(|(new, old)| Arc::ptr_eq(new, old)));
}

#[test]
fn streamed_text_changes_only_the_entry_that_grew() {
    let mut registry = registry();
    chunk(&mut registry, "a", "one");
    chunk(&mut registry, "b", "two");
    let mut projector = Projector::default();
    let mut tree = Tree::new("i");
    tree.commit(projector.project(&registry, &agent(), 1, tree.rev() + 1));
    assert_eq!(registry.sessions["s"].state.timeline.as_ref().unwrap().entries().len(), 2);
    chunk(&mut registry, "b", " more");
    let rev = tree.commit(projector.project(&registry, &agent(), 1, tree.rev() + 1)).unwrap();
    assert_eq!(tree.get("/sessions/s/entries/1").unwrap().rev(), rev);
    assert_eq!(tree.get("/sessions/s/entries/0").unwrap().rev(), 1);
    assert_eq!(tree.get("/sessions/s/entries").unwrap().rev(), 1, "no entry was added");
}

#[test]
fn streamed_history_matches_a_fresh_projection_across_tail_and_earlier_edits() {
    let mut registry = registry();
    let mut projector = Projector::default();
    let mut tree = Tree::new("i");
    for i in 0..12 {
        chunk(&mut registry, &format!("a{i}"), "body");
    }
    registry
        .append_session_update(
            "s",
            json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"old"}),
        )
        .unwrap();
    chunk(&mut registry, "tail", "first");
    project_at(&mut projector, &mut tree, &registry).unwrap();
    let retained = tree.clone();
    let original = at(&tree, "/sessions/s");
    for update in [
        agent_message(" second", "tail"),
        agent_message(" third", "tail"),
        json!({"sessionUpdate":"tool_call_update","toolCallId":"t","title":"new"}),
        agent_message(" fourth", "tail"),
        user("next turn", Some("q")),
        agent_message("new output", "new"),
    ] {
        registry.append_session_update("s", update).unwrap();
        project_at(&mut projector, &mut tree, &registry).unwrap();
        let fresh = tree_of(&registry);
        assert_eq!(at(&tree, "/sessions/s"), at(&fresh, "/sessions/s"));
        assert_eq!(
            tree.get("/sessions/s").unwrap().hash(),
            fresh.get("/sessions/s").unwrap().hash()
        );
    }
    assert_eq!(at(&retained, "/sessions/s"), original);
}

#[test]
fn an_unchanged_entry_is_published_with_the_same_value_object() {
    let mut registry = registry();
    chunk(&mut registry, "a", "one");
    let mut projector = Projector::default();
    let first = projector.project(&registry, &agent(), 1, 1);
    let second = projector.project(&registry, &agent(), 1, 1);
    let session = |tree: &BTreeMap<String, Spec>| {
        let Spec::Map(sessions) = &tree["sessions"] else {
            unreachable!()
        };
        let Spec::Shared(session) = &sessions["s"] else {
            unreachable!()
        };
        session.clone()
    };
    assert!(Arc::ptr_eq(&session(&first), &session(&second)));
}

#[test]
fn a_replaced_history_replaces_the_entries_and_a_released_session_forgets_them() {
    let mut registry = registry();
    chunk(&mut registry, "a", "one");
    chunk(&mut registry, "b", "two");
    let mut projector = Projector::default();
    projector.project(&registry, &agent(), 1, 1);
    assert_eq!(projector.sessions["s"].entries.len(), 2);
    registry.register_cold("s");
    projector.project(&registry, &agent(), 1, 1);
    assert!(projector.sessions["s"].entries.is_empty());
    registry.sessions.get_mut("s").unwrap().state.live.as_mut().unwrap().lifecycle =
        crate::runtime_state::SessionLifecycle::Closed;
    projector.project(&registry, &agent(), 1, 1);
    assert!(!projector.sessions.contains_key("s"));
}

fn image(data: &str) -> Value {
    json!({ "type": "image", "data": data, "mimeType": "image/png" })
}

fn tool_content(blocks: &[Value]) -> Vec<Value> {
    blocks.iter().map(|block| json!({ "type": "content", "content": block })).collect()
}

#[test]
fn attachments_follow_entries_across_reuse_and_content_replacement() {
    let mut registry = registry();
    let (a, b) = (image("AAAA"), image("BBBB"));
    let id = super::super::timeline_doc::attachment_id;
    for (tool, blocks) in [("t1", vec![a.clone(), a.clone()]), ("t2", vec![a.clone()])] {
        registry.append_session_update("s", json!({ "sessionUpdate": "tool_call",
            "toolCallId": tool, "title": "shot", "content": tool_content(&blocks) })).unwrap();
    }
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry).unwrap();
    assert_eq!(at(&tree, "/sessions/s/entries/0")["call"]["content"][0]["content"]["id"], id(&a));
    assert_eq!(projector.attachment("s", &id(&a)), Some(&a));
    assert_eq!(projector.attachment("s", "unknown"), None);
    assert_eq!(projector.attachment("other", &id(&a)), None);
    assert_eq!(projector.sessions["s"].attachments.len(), 1, "duplicate references share one block");

    // Reusing an unchanged published entry must not count its references again.
    project_at(&mut projector, &mut tree, &registry);
    project_at(&mut projector, &mut tree, &registry);
    for (tool, blocks, a_held, b_held) in [
        ("t1", vec![a.clone(), b.clone()], true, true),
        ("t1", vec![b.clone()], true, true),
        ("t2", vec![], false, true),
        ("t1", vec![], false, false),
    ] {
        registry.append_session_update("s", json!({ "sessionUpdate": "tool_call_update",
            "toolCallId": tool, "content": tool_content(&blocks) })).unwrap();
        project_at(&mut projector, &mut tree, &registry).unwrap();
        assert_eq!(projector.attachment("s", &id(&a)), a_held.then_some(&a));
        assert_eq!(projector.attachment("s", &id(&b)), b_held.then_some(&b));
    }
    assert_eq!(projector.sessions["s"].attachments.len(), 0);
}

#[test]
fn a_load_changes_served_attachments_only_when_its_history_is_installed() {
    let mut registry = registry();
    let (a, b, candidate) = (image("AAAA"), image("BBBB"), image("CCCC"));
    let id = super::super::timeline_doc::attachment_id;
    for (tool, block) in [("t1", &a), ("t2", &b)] {
        registry.append_session_update("s", json!({ "sessionUpdate": "tool_call",
            "toolCallId": tool, "title": "shot", "content": tool_content(&[block.clone()]) })).unwrap();
    }
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry).unwrap();
    for attempt in ["failed", "installed"] {
        registry.begin_load("s", attempt).unwrap();
        registry.append_load_update("s", attempt, json!({ "sessionUpdate": "agent_message_chunk",
            "messageId": "replayed", "content": candidate })).unwrap();
        project_at(&mut projector, &mut tree, &registry);
        assert_eq!(projector.attachment("s", &id(&a)), Some(&a));
        assert_eq!(projector.attachment("s", &id(&b)), Some(&b));
        assert_eq!(projector.attachment("s", &id(&candidate)), None, "a private candidate is not served");
        if attempt == "failed" {
            registry.fail_load("s", attempt, "load failed", true).unwrap();
            project_at(&mut projector, &mut tree, &registry);
            assert_eq!(projector.attachment("s", &id(&a)), Some(&a));
            assert_eq!(projector.attachment("s", &id(&b)), Some(&b));
            assert_eq!(projector.attachment("s", &id(&candidate)), None);
        } else {
            registry.commit_load("s", attempt).unwrap();
            project_at(&mut projector, &mut tree, &registry).unwrap();
        }
    }
    assert_eq!(at(&tree, "/sessions/s/entries").as_array().unwrap().len(), 1);
    assert_eq!(projector.attachment("s", &id(&a)), None, "the replaced entry no longer references it");
    assert_eq!(projector.attachment("s", &id(&b)), None, "the removed trailing entry releases it");
    assert_eq!(projector.attachment("s", &id(&candidate)), Some(&candidate));
}

#[test]
fn forgetting_a_history_or_releasing_a_session_releases_only_its_attachments() {
    let mut registry = registry();
    registry.open_new("epoch", "other", "/work", json!({ "sessionId": "other" })).unwrap();
    let block = image("AAAA");
    let id = super::super::timeline_doc::attachment_id(&block);
    for session in ["s", "other"] {
        registry.append_session_update(session, json!({ "sessionUpdate": "agent_message_chunk",
            "content": block })).unwrap();
    }
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry).unwrap();
    registry.register_cold("s");
    project_at(&mut projector, &mut tree, &registry).unwrap();
    assert_eq!(projector.attachment("s", &id), None);
    assert_eq!(projector.attachment("other", &id), Some(&block));
    registry.sessions.get_mut("other").unwrap().state.live.as_mut().unwrap().lifecycle =
        crate::runtime_state::SessionLifecycle::Closed;
    project_at(&mut projector, &mut tree, &registry).unwrap();
    assert_eq!(projector.attachment("other", &id), None);
    assert!(!projector.sessions.contains_key("other"));
}

// --- historyRev and heldSince (§4.2) -------------------------------------------------

fn project_at(projector: &mut Projector, tree: &mut Tree, registry: &SessionRegistry) -> Option<u64> {
    tree.commit(projector.project(registry, &agent(), 1, tree.rev() + 1))
}

#[test]
fn a_session_is_held_since_the_revision_that_installed_it_and_keeps_it() {
    let mut registry = SessionRegistry::new("epoch");
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry);
    registry
        .open_new("epoch", "s", "/work", json!({ "sessionId": "s" }))
        .unwrap();
    let installed = project_at(&mut projector, &mut tree, &registry).unwrap();
    chunk(&mut registry, "m", "hi");
    project_at(&mut projector, &mut tree, &registry).unwrap();
    let session = at(&tree, "/sessions/s");
    assert_eq!(session["heldSince"], installed);
    assert_eq!(session["historyRev"], installed, "a new session's history is installed with it");
}

#[test]
fn growing_the_history_keeps_its_revision_and_replacing_it_takes_the_new_one() {
    let mut registry = registry();
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    let first = project_at(&mut projector, &mut tree, &registry).unwrap();
    chunk(&mut registry, "m", "hi");
    project_at(&mut projector, &mut tree, &registry).unwrap();
    assert_eq!(at(&tree, "/sessions/s")["historyRev"], first);

    registry.register_cold("s");
    let unknown = project_at(&mut projector, &mut tree, &registry).unwrap();
    assert!(at(&tree, "/sessions/s").get("historyRev").is_none());

    registry.register_new("s");
    let replaced = project_at(&mut projector, &mut tree, &registry).unwrap();
    let session = at(&tree, "/sessions/s");
    assert!(replaced > unknown);
    assert_eq!(session["historyRev"], replaced);
    assert_eq!(session["heldSince"], first, "the session stayed held");
}

#[test]
fn a_session_released_and_held_again_is_held_since_the_later_revision() {
    let mut registry = registry();
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    let first = project_at(&mut projector, &mut tree, &registry).unwrap();
    registry.sessions.get_mut("s").unwrap().state.live.as_mut().unwrap().lifecycle =
        crate::runtime_state::SessionLifecycle::Closed;
    project_at(&mut projector, &mut tree, &registry).unwrap();
    registry.sessions.get_mut("s").unwrap().state.live.as_mut().unwrap().lifecycle =
        crate::runtime_state::SessionLifecycle::Active;
    let again = project_at(&mut projector, &mut tree, &registry).unwrap();
    assert!(again > first);
    assert_eq!(at(&tree, "/sessions/s")["heldSince"], again);
}

// --- the turn index (§4.3) ----------------------------------------------------------

use crate::protocol::timeline::{PromptEnd, Timeline};

fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn user(text: &str, id: Option<&str>) -> Value {
    let mut update = json!({ "sessionUpdate": "user_message_chunk", "content": text_block(text) });
    if let Some(id) = id {
        update["messageId"] = json!(id);
    }
    update
}

fn agent_message(text: &str, id: &str) -> Value {
    json!({ "sessionUpdate": "agent_message_chunk", "messageId": id, "content": text_block(text) })
}

fn head(start: usize, length: usize, id: Option<&str>, state: TurnState, output: Option<usize>) -> TurnHead {
    TurnHead {
        history_rev: 9,
        start,
        length,
        message_id: id.map(String::from),
        state,
        output,
    }
}

#[test]
fn turns_are_the_partition_of_the_entries_with_their_output() {
    let mut timeline = Timeline::default();
    for update in [
        agent_message("preface", "p"),
        user("q1", Some("u1")),
        json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "title": "x" }),
        agent_message("a1", "a1"),
        agent_message("a1b", "a2"),
        user("q2", Some("u2")),
        json!({ "sessionUpdate": "tool_call", "toolCallId": "t2", "title": "y" }),
    ] {
        timeline.reduce(&update, None);
    }
    assert_eq!(
        turn_heads(&timeline, 9),
        vec![
            head(0, 1, None, TurnState::Ended, Some(0)),
            head(1, 4, Some("u1"), TurnState::Ended, Some(4)),
            head(5, 2, Some("u2"), TurnState::Ended, None),
        ]
    );
}

#[test]
fn a_turn_runs_exactly_while_its_prompt_has_no_end() {
    let mut timeline = Timeline::default();
    timeline.begin_prompt(&[text_block("a")]);
    timeline.reduce(&agent_message("x", "m"), None);
    assert_eq!(turn_heads(&timeline, 9)[0].state, TurnState::Running);
    timeline.end_prompt(PromptEnd::Response(json!({ "stopReason": "end_turn" })));
    assert_eq!(turn_heads(&timeline, 9)[0].state, TurnState::Ended);
    timeline.begin_prompt(&[text_block("b")]);
    let turns = turn_heads(&timeline, 9);
    assert_eq!((turns[0].state, turns[1].state), (TurnState::Ended, TurnState::Running));
    assert_eq!(turns[1].output, None);
}

#[test]
fn a_new_turn_adds_to_the_index_and_leaves_the_turns_before_it_unchanged() {
    let mut registry = registry();
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    for update in [user("q", None), agent_message("a", "a")] {
        registry.append_session_update("s", update).unwrap();
    }
    project_at(&mut projector, &mut tree, &registry).unwrap();
    assert_eq!(at(&tree, "/sessions/s/turns").as_array().unwrap().len(), 1);
    let entries_rev = tree.get("/sessions/s/entries/0").unwrap().rev();

    registry.append_session_update("s", user("q more", None)).unwrap();
    project_at(&mut projector, &mut tree, &registry).unwrap();
    let turns = at(&tree, "/sessions/s/turns");
    assert_eq!(turns.as_array().unwrap().len(), 2);
    assert_eq!(tree.get("/sessions/s/entries/0").unwrap().rev(), entries_rev);
    assert_eq!(tree.get("/sessions/s/turns/0").unwrap().rev(), entries_rev, "turn 0 is unchanged");
    assert_eq!(tree.get("/sessions/s/turns/1").unwrap().rev(), tree.rev());
}

#[test]
fn turns_are_published_with_the_session_and_say_which_history_they_index() {
    let mut registry = registry();
    chunk(&mut registry, "m", "hi");
    let tree = tree_of(&registry);
    let session = at(&tree, "/sessions/s");
    assert_eq!(
        session["turns"],
        json!([{ "historyRev": session["historyRev"], "start": 0, "length": 1,
                 "state": "ended", "output": 0 }])
    );
}

#[test]
fn an_unknown_history_has_no_turns() {
    let mut registry = registry();
    registry.register_cold("s");
    assert!(at(&tree_of(&registry), "/sessions/s").get("turns").is_none());
}

// --- the operation log of a target (design §9.3) ---------------------------------------

fn ops_of(tree: &Tree, target: &str) -> Vec<Value> {
    at(tree, &format!("/{target}/ops")).as_array().unwrap().clone()
}

fn op_id(tree: &Tree, target: &str) -> String {
    at(tree, &format!("/{target}/op"))["id"].as_str().unwrap().to_string()
}

fn run(registry: &mut SessionRegistry, scope: &Scope, kind: OperationKind) -> String {
    registry.install_operation(scope, kind, json!({})).unwrap()
}

#[test]
fn the_first_operation_seen_of_a_target_is_the_baseline_and_has_no_record() {
    let registry = registry();
    let tree = tree_of(&registry);
    for target in ["global", "catalog", "sessions/s"] {
        assert_eq!(ops_of(&tree, target), Vec::<Value>::new(), "{target}");
    }
}

#[test]
fn an_admitted_operation_is_recorded_with_the_one_it_replaced_and_follows_its_status() {
    let mut registry = registry();
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry);
    let initial = op_id(&tree, "global");
    let id = run(&mut registry, &Scope::Global, OperationKind::Logout);
    let admitted = project_at(&mut projector, &mut tree, &registry).unwrap();
    assert_eq!(
        ops_of(&tree, "global"),
        vec![json!({ "id": id, "after": initial, "kind": "logout", "rev": admitted, "status": "running" })]
    );
    registry.complete_scope_operation(&Scope::Global, OperationKind::Logout, json!({}));
    project_at(&mut projector, &mut tree, &registry).unwrap();
    assert_eq!(ops_of(&tree, "global")[0]["status"], "completed");
    assert_eq!(ops_of(&tree, "global")[0]["rev"], admitted, "the commit that admitted it");

    let second = run(&mut registry, &Scope::Global, OperationKind::Logout);
    registry.fail_scope_operation(
        &Scope::Global,
        OperationKind::Logout,
        ProtocolError::agent(&json!({ "code": -32000, "message": "m".repeat(1 << 20) })),
    );
    project_at(&mut projector, &mut tree, &registry).unwrap();
    let records = ops_of(&tree, "global");
    assert_eq!(records.len(), 2);
    assert_eq!((records[1]["id"].as_str().unwrap(), records[1]["after"].as_str().unwrap()), (second.as_str(), id.as_str()));
    assert_eq!(records[1]["error"], json!({ "code": "agent_error", "agentCode": -32000 }));
    assert!(serde_json::to_string(&records).unwrap().len() < 1024, "bounded however large the Agent's error");
}

#[test]
fn an_operation_that_occupies_another_target_is_recorded_in_both_with_their_own_after() {
    let mut registry = registry();
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry);
    let (global_before, session_before) = (op_id(&tree, "global"), op_id(&tree, "sessions/s"));
    registry
        .install_operation(&Scope::Global, OperationKind::Delete, json!({ "sessionId": "s" }))
        .unwrap();
    project_at(&mut projector, &mut tree, &registry).unwrap();
    let delete = op_id(&tree, "global");
    let global = &ops_of(&tree, "global")[0];
    let session = &ops_of(&tree, "sessions/s")[0];
    assert_eq!((global["id"].as_str(), global["after"].as_str()), (Some(delete.as_str()), Some(global_before.as_str())));
    assert_eq!((session["id"].as_str(), session["after"].as_str()), (Some(delete.as_str()), Some(session_before.as_str())));
    assert_eq!(session["kind"], "delete");
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "operation ID returned in sessions/s")]
fn a_target_cannot_return_to_its_recorded_predecessor() {
    let registry = registry();
    let (mut operation, _) =
        project::shown_operation(&registry, &Scope::Session("s".into())).unwrap();
    let mut projector = Projector::default();
    let baseline = operation.id.clone();
    projector.observe("sessions/s", &operation, 1);
    operation.id = "occupier".into();
    projector.observe("sessions/s", &operation, 2);
    operation.id = baseline;
    projector.observe("sessions/s", &operation, 3);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "operation ID returned in sessions/s")]
fn a_target_cannot_return_to_an_operation_in_its_log() {
    let registry = registry();
    let (mut operation, _) =
        project::shown_operation(&registry, &Scope::Session("s".into())).unwrap();
    let mut projector = Projector::default();
    for (rev, id) in ["baseline", "first", "second", "first"]
        .into_iter()
        .enumerate()
    {
        operation.id = id.into();
        projector.observe("sessions/s", &operation, rev as u64 + 1);
    }
}

#[test]
fn a_log_keeps_the_last_sixty_four_as_an_unbroken_chain() {
    let mut registry = registry();
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry);
    let mut ids = vec![op_id(&tree, "global")];
    for _ in 0..70 {
        ids.push(run(&mut registry, &Scope::Global, OperationKind::Logout));
        project_at(&mut projector, &mut tree, &registry);
        registry.complete_scope_operation(&Scope::Global, OperationKind::Logout, json!({}));
        project_at(&mut projector, &mut tree, &registry);
    }
    let records = ops_of(&tree, "global");
    assert_eq!(records.len(), 64);
    assert_eq!(records[63]["id"], *ids.last().unwrap());
    for pair in records.windows(2) {
        assert_eq!(pair[1]["after"], pair[0]["id"], "each record replaced the one before it");
    }
    assert_eq!(records[0]["after"], ids[ids.len() - 65]);
}

#[test]
fn a_session_released_and_held_again_starts_an_empty_log() {
    let mut registry = registry();
    let (mut projector, mut tree) = (Projector::default(), Tree::new("i"));
    project_at(&mut projector, &mut tree, &registry);
    run(&mut registry, &Scope::Session("s".into()), OperationKind::Prompt);
    project_at(&mut projector, &mut tree, &registry);
    assert_eq!(ops_of(&tree, "sessions/s").len(), 1);
    registry.sessions.get_mut("s").unwrap().state.live.as_mut().unwrap().lifecycle =
        crate::runtime_state::SessionLifecycle::Closed;
    project_at(&mut projector, &mut tree, &registry);
    registry.sessions.get_mut("s").unwrap().state.live.as_mut().unwrap().lifecycle =
        crate::runtime_state::SessionLifecycle::Active;
    project_at(&mut projector, &mut tree, &registry);
    assert_eq!(ops_of(&tree, "sessions/s"), Vec::<Value>::new());
}
