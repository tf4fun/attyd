Source: https://github.com/tf4fun/branchsync/tree/7a5e8b4bbfb70812ef38ba322ecad5016c651ca1/crates/branchsync-core

Apache-2.0, see LICENSE. The manifest resolves the upstream workspace fields
locally. Only `src/tree.rs` is modified: retain an existing subtree or replace
the last list item during `commit_spec`. Repeated tail edits reuse the list
prefix and its incremental SHA-256 state. Remove this copy when upstream
supports incremental subtree commits.
