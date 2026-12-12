# ACP v1 coverage on BranchSync v1

Evidence ledger for the `attyd-bs-v1` tree served under `/bs/v1`. The
[wire contract](protocol.md) defines the paths. The [source matrix](acp-bridge-matrix.md)
defines which ACP values should reach bridge memory. Each test below establishes
the stated behavior at its own layer; two replicas can agree on a lossy projection.

- **Step 17 implemented** — current routes, direct retention tests, service and
  extension-notification evidence, and client checks are mapped below.
- **Step 19 implemented** — [bounded diagnostics](#diagnostics) from process
  pipes to the Agent settings disclosure.

## Compatibility contract

Use the pinned Rust schema, enabled SDK features and negotiated capabilities in
the [matrix](acp-bridge-matrix.md). The TypeScript SDK supplies independent
peers; it is not the field inventory. Recheck the schema diff and transport
fixtures on upgrades. Editor-only features and unadvertised optional methods
are outside the contract. See [lifecycle](acp-matrix/lifecycle.md),
[content](acp-matrix/content.md) and [services](acp-matrix/services.md).

## Protocol chain (current protocol)

Tree paths are JSON Pointers, not separate HTTP endpoints. Follow them with
`GET /bs/v1/stream?follow=/global&follow=/catalog` or read with
`GET /bs/v1/read?follow=/global` and `GET /bs/v1/nodes/{path}`.
`{target}` below is `global`, `catalog` or `sessions/<id>` with the session ID
percent-encoded as one URL segment.

| HTTP entry | Evidence in `src/server/stream_tests/tree.rs` |
| --- | --- |
| Stream alignment, changes and checks | `a_stream_starts_with_the_instance_and_a_snapshot_of_every_path_it_follows`, `a_session_path_is_followed_through_its_changes_and_verified_by_a_check` |
| Batch read, single node and `GET /bs/v1/nodes/{path}/segments/{i}` | `batch_poll_conditions_are_independent_and_instance_scoped`, `a_read_is_what_a_streams_first_event_carries_or_unchanged_for_the_version_held`, `a_device_pages_through_a_long_message_at_the_version_it_holds` |
| `POST /bs/v1/targets/{target}/ops` with `id`, `expect`, `kind`, `args`; `GET /bs/v1/targets/{target}/ops/{id}` resolves uncertain delivery | `a_write_to_a_target_is_admitted_and_its_outcome_can_be_asked_for`, `a_delayed_prompt_is_open_then_a_repeat_runs_it_once_and_the_delayed_copy_is_a_no_op`, `a_lost_fork_answer_is_resolved_on_its_source_after_another_operation` |
| `/views/<id>/output/latest`, `/views/<id>/history/<i>/<h>/output/<start>` and `/views/<id>/history/<i>/<h>/turn/<start>` are derived on demand; `/views/<id>/device/{status,interaction,output}` are separate bounded leaves | `a_read_of_a_view_materializes_it_and_a_second_read_finds_it_unchanged`, `v1_sse_budget_counts_the_exact_wire_frame_and_ends_on_overflow`; view-specific cases in `src/protocol/feed/tree_stream_tests.rs` |

Operations publish a head (`op`), detail (`opDetail`) and bounded outcome
history (`ops`) on the target. Controls, close and restart use
`POST /bs/v1/targets/{target}/actions/{action}`. Answer, dismiss and terminal
I/O use `POST /bs/v1/targets/{target}/resources/{id}/{action}`.
These are real HTTP tests under `src/server/stream_tests/`:

| ACP behavior → tree or resource | Test file and assertions |
| --- | --- |
| Initialize, EOF and explicit restart → `/global` field `agent`; passive reads do not restart | `bench/recovery.rs`: `after_an_agent_eof_global_and_catalog_reads_serve_the_last_documents_without_restarting`; `bench/restart.rs`: `restart_starts_the_connection_nothing_passive_would` |
| Authenticate/logout → `/global` operation and authenticated method | Browser gate `tests/browser/acp-ui.pw.ts`: “recovers startup through Agent-owned ACP authentication” signs in, loads the requested session, signs out and checks the disabled composer |
| New → `/global/sessions`, fork → source `/sessions/<id>`, list → `/catalog/pages` | `bench/execution.rs`: `create_fork_and_list_answer_with_their_result_or_error_when_they_end`, `a_list_returns_its_page_and_a_stale_revision_is_catalog_changed` |
| Cold load → `/sessions/<id>` or path end and `/global/loadFailures` | `tree.rs`: `a_stream_loads_a_session_the_bridge_does_not_hold_with_the_cwd_it_gave`, `a_load_the_agent_refuses_ends_the_path_with_the_error_summary`; whole failure in `src/protocol/feed/tree_stream_tests.rs`: `a_failed_load_leaves_its_whole_error_in_global_and_a_stream_of_global_sees_it` |
| Prompt → `/sessions/<id>/prompts`, `entries`, `turns`; cancel asks once and leaves the operation occupied | `bench/interactions.rs`: `a_prompt_cancel_asks_the_agent_once_and_keeps_the_session_occupied`; `bench/execution.rs`: `prompt_attachment_references_are_resolved_and_an_unknown_one_is_refused` |
| Mode/config → `/sessions/<id>/controls`; close ends the held path; delete occupies global and session | `actions.rs`: `a_control_runs_while_a_prompt_runs`, `a_boolean_option_is_set_and_one_not_offered_is_refused_before_the_agent_hears`, `closing_during_a_prompt_answers_its_pending_permissions_cancelled`; `bench/occupation.rs`: `a_held_sessions_prompt_and_its_delete_are_never_both_admitted` |
| Permission and elicitation → target `interactions`; answer one pending ID at most once, independent of other answers | `bench/interactions.rs`: `two_clients_answering_one_interaction_deliver_exactly_one`, `interactions_are_answered_one_at_a_time_and_one_the_agent_cancelled_is_gone`, `an_agent_request_without_a_running_op_starts_no_operation` |
| URL elicitation → target `urlFlows`; a finished flow can remain until dismissal | `bench/url_flows.rs`: `flows_outlive_their_operation_and_end_by_their_own_lifecycle`, `the_connection_end_leaves_the_global_flow_ended_in_the_final_document` |
| Terminal authentication → `/global/terminals` and next connection | `bench/login_terminals.rs`: `a_login_terminal_takes_input_in_order_and_is_dismissed_after_it_exits`, `a_successful_login_completes_and_a_global_only_stream_sees_the_next_connection` |
| `GET /bs/v1/sessions/{id}/attachments/{attachmentId}`, `GET /bs/v1/sessions/{id}/files?query=`, `GET /bs/v1/sessions/{id}/files/content?path=` | `bench/reads.rs`: `an_attachment_read_is_the_exact_form_bytes_its_id_hashes`, `reads_hold_nothing_and_a_released_session_serves_no_attachment`, `context_reads_follow_each_sessions_own_workspace` |
| Unknown notifications (audit Q5) | `bench/execution.rs`: `unknown_agent_notifications_are_ignored_and_the_connection_goes_on` sends both `_vendor/event` and an unknown method, observes the next message, ready phase, one connection and convergence |

## Backend behavior

Direct evidence before browser projection:

| Boundary | Rust test file and cases |
| --- | --- |
| Client capabilities, optional methods, configured MCP and workspace gates | `src/bridge.rs`: `advertises_agent_interaction_capabilities_without_editor_features`, `capability_gates_optional_methods_and_configured_features` |
| Early updates, identity and rejected setup | `src/bridge.rs`: `buffers_pre_response_updates_and_drops_late_unknown_sessions`, `invalid_early_updates_prevent_session_commit_and_clear_cleanly`. A notification carries a session ID, not the incarnation of a reused ID. |
| Replay, partial resume and rollback | `src/session_mirror.rs`: `a_load_reduces_its_replay_as_received_into_the_timeline`, `a_resume_without_a_replay_gives_partial_history_and_a_load_makes_it_complete`, `invalidated_load_attempt_cannot_commit_a_truncated_replay` |
| Recovery and release | `src/bridge/protocol_gate_tests/reconnection.rs`: `the_next_connections_diverging_replay_replaces_what_differs`, `review_resume_only_session_waits_across_eof_and_preserves_its_known_entries`; `src/bridge/protocol_gate_tests/holding.rs`: `subscribers_hold_a_loadable_session_and_the_last_one_leaving_releases_it` |
| Message boundaries, metadata, thought and tool reduction | `src/protocol/timeline/tests.rs`: `roles_do_not_join`, `the_notification_envelope_is_kept_on_its_chunk_and_splits_unequal_text`, `a_sparse_first_update_keeps_exactly_its_fields`, `an_empty_collection_clears_and_null_keeps`, `a_permission_tool_call_is_reduced_like_an_update_without_a_notification` |
| Plans, compaction and attachment lifetime | `src/protocol/timeline/tests.rs`: `a_legacy_plan_is_replaced_in_its_turn_and_snapshotted_per_turn`, `compaction_summary_error_and_meta_are_three_state`; `src/protocol/timeline_doc/tests.rs`: `tool_and_compaction_blocks_outlive_the_entry_only_while_indexed` |
| Cancel, error and late patches preserve output | `src/session_mirror.rs`: `a_cancelled_stop_reason_is_a_response_and_keeps_the_content`, `an_agent_error_is_the_prompts_end_and_keeps_the_content`, `a_late_tool_update_between_prompts_changes_its_entry_in_place`; `src/bridge.rs`: `transport_eof_is_uncertain_but_an_agent_error_is_definite_failure` |
| Commands, modes, config, session info and usage | `src/protocol/controls.rs`: `response_overrides_only_its_fields_between_early_and_later_updates`, `each_control_keeps_the_metadata_of_the_latest_source_that_set_it`, `config_options_distinguish_never_provided_from_provided_empty`, `usage_without_cost_keeps_the_last_known_cost` |
| Inbound `$/cancel_request` and ownership | `src/bridge/coordinator_tests.rs`: `wire_permission_and_elicitation_cancel_precede_the_following_session_update`; `src/bridge/agent_dispatch.rs`: `captured_cancel_drops_only_its_interaction_for_session_and_global_scopes` |
| Filesystem roots, read-only and partial failure | `src/filesystem.rs`: `confines_primary_and_additional_roots_and_honors_read_only`, `write_errors_identify_path_stage_and_possible_partial_changes`. The diagnostics quota is not a workspace content limit. |
| Terminal output, release and auth input | `src/terminal.rs`: `terminal_exit_is_published_only_after_stdout_and_stderr_are_drained`; `src/runtime_state.rs`: `a_released_terminal_a_tool_embeds_keeps_its_frozen_output`; `src/auth_terminal.rs`: `reports_cancellation_and_rejects_stale_input` |
| MCP connection isolation and relay | `src/mcp.rs`: `isolates_unknown_connections_and_closes_empty_manager`; `scripts/acp-protocol-smoke.ts` exercises nested callbacks, errors, cancellation and reconnect with `tests/fixtures/fake-mcp-server.ts` |

## Diagnostics

`/global/diagnostics` is one replaceable value; see [protocol §4.7](protocol.md#47-diagnostics).

- `src/protocol/diagnostics.rs`: `captures_both_pipes_and_truncates_at_utf8_boundaries`
  and `evicts_oldest_by_count_and_bytes` exercise the 512-byte fragment limit,
  64-entry cap and independent 16 KiB text cap.
- `src/protocol/feed/tree_stream_tests.rs`: `diagnostics_survive_session_commits_but_not_connection_end`.
  `src/bridge.rs`: `diagnostics_follow_agent_and_mcp_stderr_and_reset_on_disconnect`
  follows the node across real child-process runs with a shared publication.
- `tests/acp-presentation.test.tsx`: “hides empty diagnostics and expands the counted
  tail with sources and truncation”. The entry is in Agent settings.

## Verification entry points

1. `ATTYD_SKIP_WEB_BUILD=1 RUST_TEST_THREADS=2 cargo test protocol::` checks
   protocol reduction, feed, tree shape and generated `shared/protocol.ts`.
2. `LANG=en_US.UTF-8 npm run check` checks four TypeScript projects, Vitest and
   the production bundle. `tests/tree-shape.test.ts` shares
   `tests/fixtures/protocol-r4-shape.json` with `src/protocol/views/tests.rs`
   (`every_node_of_the_tree_is_of_the_kind_the_shape_names`,
   `device_leaves_are_on_demand_and_bounded_even_with_json_escapes` checks device budgets).
   `tests/tree-replica.test.ts`,
   `tests/scope-feed.test.ts`, `tests/use-acp.test.tsx` and
   `tests/thread-markdown.test.ts` cover verification, projection, workspace and export.
3. `ATTYD_SKIP_WEB_BUILD=1 RUST_TEST_THREADS=2 cargo test` includes the
   coordinator, processes and HTTP cases above. Append a Rust case name to
   select a single regression.
4. Additional suites ([setup](testing.md)): `npm run test:remote`
   (`scripts/rust-remote-smoke.ts`, HTTP/SSE and WebSocket), `npm run test:ui`
   (`scripts/ui-smoke.ts`, stdio and production UI host), `node --import tsx scripts/acp-protocol-smoke.ts`
   after a debug build, and `npm run test:browser` (including
   `tests/browser/acp-ui.pw.ts` for menus, interactions, reconnect and Markdown).
   These are separate from `npm run check`.
