use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use uuid::Uuid;

use crate::history_cache::HistoryCache;
use crate::protocol::registry::ScopeOps;
use crate::runtime_state::{
    PendingInteraction, RuntimeEffect, SessionLifecycle, SessionLiveState, UrlFlow,
};
use crate::session_observers::SessionWork;
use crate::session_resources::{
    ElicitationResponder, HistorySyncOwner, HistorySyncResources, PermissionResponder,
    SessionResourceOwner, SessionResources, UrlRegistration,
};
use crate::session_state::{MirrorError, SessionState};

/// The only map entry for a session: cloneable business data and non-cloneable
/// external handles have the same lifetime, without another map.
pub(crate) struct SessionEntry {
    pub(crate) state: TrackedState,
    pub(crate) resources: SessionResources,
}

/// A stamp covers all ways of mutating the session, including direct field
/// updates. A replacement with the same ID must never inherit an old stamp.
pub(crate) struct TrackedState {
    inner: SessionState,
    stamp: Arc<()>,
}

impl TrackedState {
    pub(crate) fn stamp(&self) -> &Arc<()> {
        &self.stamp
    }
}

impl std::ops::Deref for TrackedState {
    type Target = SessionState;
    fn deref(&self) -> &SessionState {
        &self.inner
    }
}

impl std::ops::DerefMut for TrackedState {
    fn deref_mut(&mut self) -> &mut SessionState {
        Arc::make_mut(&mut self.stamp);
        &mut self.inner
    }
}

pub(crate) struct SessionRef<'a> {
    pub(crate) live: &'a SessionLiveState,
}

impl SessionEntry {
    pub(crate) fn new(state: SessionState) -> Self {
        Self {
            state: TrackedState {
                inner: state,
                stamp: Arc::default(),
            },
            resources: SessionResources::default(),
        }
    }
}

/// Owns each session once. History and live transitions operate on the same entry.
pub(crate) struct SessionRegistry {
    pub(crate) epoch: String,
    pub(crate) next_operation: u64,
    pub(crate) sessions: BTreeMap<String, SessionEntry>,
    pub(crate) permission_owners: HashMap<String, SessionResourceOwner>,
    pub(crate) elicitation_owners: HashMap<String, SessionResourceOwner>,
    pub(crate) url_owners: HashMap<String, UrlRegistration>,
    pub(crate) history: HistoryCache,
    pub(crate) request_elicitations: BTreeMap<String, PendingInteraction>,
    pub(crate) request_url_flows: BTreeMap<String, UrlFlow>,
    pub(crate) resolved_request_elicitations: VecDeque<String>,
    pub(crate) resolved_request_url_flows: VecDeque<String>,
    pub(crate) effects: VecDeque<RuntimeEffect>,
    /// Protocol v2 operation slots of `global` and `catalog`, and occupation.
    pub(crate) scopes: ScopeOps,
}

impl SessionRegistry {
    pub(crate) fn session_ref(&self, session_id: &str) -> Option<SessionRef<'_>> {
        let state = &self.sessions.get(session_id)?.state;
        Some(SessionRef {
            live: state.live.as_ref()?,
        })
    }

    pub(crate) fn active_session(&self, session_id: &str) -> Option<SessionRef<'_>> {
        self.session_ref(session_id)
            .filter(|session| session.live.lifecycle == SessionLifecycle::Active)
    }

    pub(crate) fn resource_session(&self, session_id: &str) -> Option<SessionRef<'_>> {
        self.session_ref(session_id).filter(|session| {
            matches!(
                session.live.lifecycle,
                SessionLifecycle::Attaching
                    | SessionLifecycle::Active
                    | SessionLifecycle::Closing
                    | SessionLifecycle::ClosingForDelete
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn allocated_session_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|entry| entry.state.live.is_some())
            .count()
    }

    pub(crate) fn resource_owner(
        &self,
        session_id: &str,
    ) -> Result<SessionResourceOwner, MirrorError> {
        self.resources(session_id)?;
        Ok(SessionResourceOwner::new(self.epoch.clone(), session_id))
    }

    pub(crate) fn owns_resources(&self, owner: &SessionResourceOwner) -> bool {
        owner.epoch == self.epoch && self.sessions.contains_key(&owner.session_id)
    }

    /// The flow accepted from `interaction_id`, in whatever status: the session that holds it
    /// (none for a request-scoped one) and the Agent's elicitation ID.
    pub(crate) fn url_flow_named(&self, interaction_id: &str) -> Option<(Option<String>, String)> {
        let named = |flows: &BTreeMap<String, UrlFlow>| {
            flows
                .iter()
                .find(|(_, flow)| flow.registration_id == interaction_id)
                .map(|(elicitation_id, _)| elicitation_id.clone())
        };
        if let Some(elicitation_id) = named(&self.request_url_flows) {
            return Some((None, elicitation_id));
        }
        self.sessions.iter().find_map(|(session_id, entry)| {
            let live = entry.state.live.as_ref()?;
            Some((Some(session_id.clone()), named(&live.url_flows)?))
        })
    }

    /// Build the lightweight route from the canonical accepted flow's identity.
    pub(crate) fn register_url_route(
        &mut self,
        elicitation_id: &str,
        owner: Option<SessionResourceOwner>,
    ) -> Result<(), MirrorError> {
        if self.url_owners.contains_key(elicitation_id) {
            return Err(MirrorError::OperationMismatch);
        }
        let flow = match &owner {
            Some(owner) => {
                if !self.owns_resources(owner) {
                    return Err(MirrorError::UnknownSession);
                }
                self.sessions
                    .get(&owner.session_id)
                    .and_then(|entry| entry.state.live.as_ref())
                    .and_then(|live| live.url_flows.get(elicitation_id))
            }
            None => self.request_url_flows.get(elicitation_id),
        }
        .ok_or(MirrorError::OperationMismatch)?;
        let registration_id = flow.registration_id.clone();
        self.url_owners.insert(
            elicitation_id.to_string(),
            UrlRegistration {
                owner,
                registration_id,
            },
        );
        Ok(())
    }

    pub(crate) fn take_url_route(
        &mut self,
        elicitation_id: &str,
        expected: &UrlRegistration,
    ) -> Option<UrlRegistration> {
        if self.url_owners.get(elicitation_id) != Some(expected) {
            return None;
        }
        self.url_owners.remove(elicitation_id)
    }

    pub(crate) fn permission(
        &self,
        interaction_id: &str,
    ) -> Option<(&SessionResourceOwner, &PermissionResponder)> {
        let owner = self.permission_owners.get(interaction_id)?;
        if !self.owns_resources(owner) {
            return None;
        }
        let pending = self
            .resources(&owner.session_id)
            .ok()?
            .permissions
            .get(interaction_id)?;
        Some((owner, pending))
    }

    pub(crate) fn insert_permission(
        &mut self,
        owner: SessionResourceOwner,
        interaction_id: String,
        pending: PermissionResponder,
    ) -> Result<(), MirrorError> {
        if !self.owns_resources(&owner) {
            return Err(MirrorError::UnknownSession);
        }
        if self.permission_owners.contains_key(&interaction_id) {
            return Err(MirrorError::OperationMismatch);
        }
        self.resources_mut(&owner.session_id)?
            .permissions
            .insert(interaction_id.clone(), pending);
        self.permission_owners.insert(interaction_id, owner);
        Ok(())
    }

    pub(crate) fn take_permission(
        &mut self,
        interaction_id: &str,
        expected: &SessionResourceOwner,
    ) -> Option<PermissionResponder> {
        if self.permission_owners.get(interaction_id) != Some(expected) {
            return None;
        }
        self.permission_owners.remove(interaction_id);
        if !self.owns_resources(expected) {
            return None;
        }
        self.resources_mut(&expected.session_id)
            .ok()?
            .permissions
            .remove(interaction_id)
    }

    pub(crate) fn elicitation(
        &self,
        interaction_id: &str,
    ) -> Option<(&SessionResourceOwner, &ElicitationResponder)> {
        let owner = self.elicitation_owners.get(interaction_id)?;
        if !self.owns_resources(owner) {
            return None;
        }
        let pending = self
            .resources(&owner.session_id)
            .ok()?
            .elicitations
            .get(interaction_id)?;
        Some((owner, pending))
    }

    pub(crate) fn insert_elicitation(
        &mut self,
        owner: SessionResourceOwner,
        interaction_id: String,
        pending: ElicitationResponder,
    ) -> Result<(), MirrorError> {
        if !self.owns_resources(&owner) {
            return Err(MirrorError::UnknownSession);
        }
        if self.elicitation_owners.contains_key(&interaction_id) {
            return Err(MirrorError::OperationMismatch);
        }
        self.resources_mut(&owner.session_id)?
            .elicitations
            .insert(interaction_id.clone(), pending);
        self.elicitation_owners.insert(interaction_id, owner);
        Ok(())
    }

    pub(crate) fn take_elicitation(
        &mut self,
        interaction_id: &str,
        expected: &SessionResourceOwner,
    ) -> Option<ElicitationResponder> {
        if self.elicitation_owners.get(interaction_id) != Some(expected) {
            return None;
        }
        self.elicitation_owners.remove(interaction_id);
        if !self.owns_resources(expected) {
            return None;
        }
        self.resources_mut(&expected.session_id)
            .ok()?
            .elicitations
            .remove(interaction_id)
    }

    pub(crate) fn resources(&self, session_id: &str) -> Result<&SessionResources, MirrorError> {
        self.sessions
            .get(session_id)
            .map(|entry| &entry.resources)
            .ok_or(MirrorError::UnknownSession)
    }

    pub(crate) fn resources_mut(
        &mut self,
        session_id: &str,
    ) -> Result<&mut SessionResources, MirrorError> {
        self.sessions
            .get_mut(session_id)
            .map(|entry| &mut entry.resources)
            .ok_or(MirrorError::UnknownSession)
    }

    /// One history workflow owns the session's optional sync slot for its whole
    /// lifetime. Registration cancels any armed idle countdown: work is live
    /// from this transaction onward, including future retry waits.
    pub(crate) fn begin_history_sync(
        &mut self,
        owner: &HistorySyncOwner,
    ) -> Result<(), MirrorError> {
        if owner.session.epoch != self.epoch {
            return Err(MirrorError::OperationMismatch);
        }
        let resources = self.resources_mut(&owner.session.session_id)?;
        if resources.history_sync.is_some() {
            return Err(MirrorError::OperationMismatch);
        }
        resources.observers.stop_absence();
        resources.history_sync = Some(HistorySyncResources {
            flow_id: owner.flow_id.clone(),
            cancellation: owner.cancellation.clone(),
        });
        Ok(())
    }

    /// An admitted business operation takes over the session's projection. The
    /// slot is released atomically with that admission — the successor owns the
    /// idle interval from its own settle — but the parked continuation's token
    /// is not fired: it still wakes at its own deadline, sees `Superseded`, and
    /// reports the projection exactly as the successor left it.
    pub(crate) fn supersede_history_sync(&mut self, session_id: &str) {
        if let Ok(resources) = self.resources_mut(session_id) {
            resources.history_sync = None;
        }
    }

    /// Only the exact flow identity may release the slot: a stale owner's late
    /// finish must not strip a replacement workflow's protection.
    pub(crate) fn finish_history_sync(&mut self, owner: &HistorySyncOwner) {
        if let Ok(resources) = self.resources_mut(&owner.session.session_id)
            && resources
                .history_sync
                .as_ref()
                .is_some_and(|sync| sync.flow_id == owner.flow_id)
        {
            resources.history_sync = None;
        }
    }

    /// How a waking continuation's flow identity compares to the live slot.
    pub(crate) fn history_sync_status(&self, owner: &HistorySyncOwner) -> HistorySyncStatus {
        match self.sessions.get(&owner.session.session_id) {
            Some(entry) if owner.session.epoch == self.epoch => {
                match &entry.resources.history_sync {
                    Some(sync) if sync.flow_id == owner.flow_id => HistorySyncStatus::Owned,
                    _ => HistorySyncStatus::Superseded,
                }
            }
            _ => HistorySyncStatus::Gone,
        }
    }

    /// The single retirement-side work query: one allocation's admission state
    /// plus its outstanding resource flows.
    pub(crate) fn work(&self, session_id: &str) -> Option<SessionWork> {
        self.sessions.get(session_id).map(SessionWork::of)
    }

    pub(crate) fn iter_entries(&self) -> impl Iterator<Item = &SessionEntry> {
        self.sessions.values()
    }

    /// Final physical removal is centralized so pending senders are answered and
    /// observer/materialization cancellation tokens are never silently discarded.
    pub(crate) fn cancel_resources(&mut self, session_id: &str) {
        let Some(entry) = self.sessions.get_mut(session_id) else {
            return;
        };
        entry.resources.cancel();
        let owner = SessionResourceOwner::new(self.epoch.clone(), session_id);
        self.permission_owners.retain(|_, route| route != &owner);
        self.elicitation_owners.retain(|_, route| route != &owner);
        self.url_owners
            .retain(|_, route| route.owner.as_ref() != Some(&owner));
    }

    pub(crate) fn retire_entry(&mut self, session_id: &str) {
        self.cancel_resources(session_id);
        self.sessions.remove(session_id);
    }

    pub(crate) fn new(epoch: impl Into<String>) -> Self {
        let epoch = epoch.into();
        Self {
            history: HistoryCache::default(),
            epoch,
            next_operation: 0,
            sessions: BTreeMap::new(),
            permission_owners: HashMap::new(),
            elicitation_owners: HashMap::new(),
            url_owners: HashMap::new(),
            request_elicitations: BTreeMap::new(),
            request_url_flows: BTreeMap::new(),
            resolved_request_elicitations: VecDeque::new(),
            resolved_request_url_flows: VecDeque::new(),
            effects: VecDeque::new(),
            scopes: ScopeOps::default(),
        }
    }
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::new(Uuid::new_v4().to_string())
    }
}

/// A waking history continuation's relationship to the live sync slot.
pub(crate) enum HistorySyncStatus {
    /// The slot still belongs to this flow: the next attempt may proceed.
    Owned,
    /// The session lost the slot to an admitted business operation or a
    /// successor flow: yield without another attempt or fallback write.
    Superseded,
    /// The session or epoch is gone: finish as cancelled.
    Gone,
}

#[cfg(test)]
mod tests {
    use super::*;

    use agent_client_protocol::schema::v1::{
        CreateElicitationResponse, ElicitationAction, RequestPermissionOutcome,
        RequestPermissionResponse,
    };
    use serde_json::json;
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;

    use crate::runtime_state::SessionOperationKind;
    use crate::semantic::SessionUpdateSemanticState;
    use crate::session_resources::{
        ElicitationResponder, MaterializationResources, PermissionResponder, ReplayValidationBackup,
    };

    #[test]
    fn canonical_access_distinguishes_attachment_active_and_cleanup_owners() {
        let mut registry = SessionRegistry::default();
        let epoch = registry.epoch().to_string();
        registry
            .start_attachment(
                &epoch,
                "session",
                "/workspace",
                "load",
                SessionOperationKind::Load,
            )
            .unwrap();
        assert!(registry.active_session("session").is_none());
        assert_eq!(
            registry.resource_session("session").unwrap().live.cwd,
            std::path::Path::new("/workspace")
        );
        registry
            .complete_attachment(
                &epoch,
                "session",
                "load",
                SessionOperationKind::Load,
                json!({}),
            )
            .unwrap();
        registry.register_new("session");
        assert!(registry.active_session("session").is_some());
        registry
            .start_reload(&epoch, "session", "reload", SessionOperationKind::Load)
            .unwrap();
        assert_eq!(
            registry.allocated_session_count(),
            1,
            "reload reuses its existing allocation"
        );
        registry
            .fail_reload(&epoch, "session", "reload", json!({}))
            .unwrap();
        registry
            .start_operation(
                &epoch,
                "session",
                "close",
                SessionOperationKind::Close,
                "closing",
            )
            .unwrap();
        assert!(registry.active_session("session").is_none());
        assert!(registry.resource_session("session").is_some());
        registry.close_session(&epoch, "session", "close").unwrap();
        assert!(registry.resource_session("session").is_none());
        assert_eq!(
            registry.allocated_session_count(),
            1,
            "physical cleanup still owns its allocation"
        );
        registry
            .finish_session_cleanup(
                "session",
                crate::session_state::SessionAdmission::Close,
                "close",
            )
            .unwrap();
        assert_eq!(registry.allocated_session_count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn native_workspace_path_is_preserved_until_projection() {
        use std::os::unix::ffi::OsStringExt;
        let mut registry = SessionRegistry::default();
        let cwd =
            std::path::PathBuf::from(std::ffi::OsString::from_vec(b"/workspace-\xff".to_vec()));
        let epoch = registry.epoch().to_string();
        registry
            .open_new(&epoch, "session", cwd.clone(), json!({}))
            .unwrap();
        assert_eq!(registry.active_session("session").unwrap().live.cwd, cwd);
        assert_eq!(
            registry.session("session").unwrap().cwd,
            cwd.to_string_lossy()
        );
    }

    struct WaitingResources {
        permission: oneshot::Receiver<RequestPermissionResponse>,
        elicitation: oneshot::Receiver<CreateElicitationResponse>,
        materialization: CancellationToken,
    }

    fn populate(registry: &mut SessionRegistry, session_id: &str) -> WaitingResources {
        let resources = registry.resources_mut(session_id).unwrap();
        let (permission_sender, permission) = oneshot::channel();
        resources.permissions.insert(
            "permission".to_string(),
            PermissionResponder {
                tool_call_id: "tool".to_string(),
                sender: permission_sender,
            },
        );
        let (elicitation_sender, elicitation) = oneshot::channel();
        resources.elicitations.insert(
            "elicitation".to_string(),
            ElicitationResponder {
                url_elicitation_id: Some("url".to_string()),
                sender: elicitation_sender,
            },
        );
        let materialization = CancellationToken::new();
        resources.materialization = Some(MaterializationResources {
            attempt_id: "materialization".to_string(),
            cancellation: materialization.clone(),
            failure_recorded: false,
        });
        resources.validation = Some(SessionUpdateSemanticState::default());
        resources.replay_validation_backup = Some(ReplayValidationBackup {
            attempt_id: "populated".to_string(),
            previous: Some(SessionUpdateSemanticState::default()),
        });
        resources
            .attachment
            .control_candidate
            .updates
            .push(json!({ "sessionUpdate": "current_mode_update", "currentModeId": "plan" }));
        resources.attachment.control_candidate.bytes = 12;
        let owner = registry.resource_owner(session_id).unwrap();
        registry
            .permission_owners
            .insert("permission".to_string(), owner.clone());
        registry
            .elicitation_owners
            .insert("elicitation".to_string(), owner.clone());
        registry.url_owners.insert(
            "url".to_string(),
            UrlRegistration {
                owner: Some(owner),
                registration_id: "accepted-url".to_string(),
            },
        );
        WaitingResources {
            permission,
            elicitation,
            materialization,
        }
    }

    fn assert_waiting(waiting: &mut WaitingResources) {
        assert!(matches!(
            waiting.permission.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            waiting.elicitation.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(!waiting.materialization.is_cancelled());
    }

    fn assert_cancelled(waiting: &mut WaitingResources) {
        assert_eq!(
            serde_json::to_value(waiting.permission.try_recv().unwrap()).unwrap(),
            serde_json::to_value(RequestPermissionResponse::new(
                RequestPermissionOutcome::Cancelled
            ))
            .unwrap()
        );
        assert_eq!(
            serde_json::to_value(waiting.elicitation.try_recv().unwrap()).unwrap(),
            serde_json::to_value(CreateElicitationResponse::new(ElicitationAction::Cancel))
                .unwrap()
        );
        assert!(waiting.materialization.is_cancelled());
    }

    #[test]
    fn history_reset_keeps_all_non_cloneable_resources() {
        let mut registry = SessionRegistry::new("epoch");
        registry.register_new("session");
        let mut waiting = populate(&mut registry, "session");
        registry.register_cold("session");
        registry.clear_history_for_replacement("session");
        registry.register_new("session");
        assert_waiting(&mut waiting);
        let resources = registry.resources("session").unwrap();
        assert!(resources.validation.is_some());
        assert_eq!(
            resources
                .replay_validation_backup
                .as_ref()
                .unwrap()
                .attempt_id,
            "populated"
        );
        assert_eq!(resources.attachment.control_candidate.updates.len(), 1);
        assert_eq!(resources.attachment.control_candidate.bytes, 12);
        assert_eq!(
            resources.materialization.as_ref().unwrap().attempt_id,
            "materialization"
        );
    }

    #[test]
    fn physical_removal_answers_waiters_and_responders_and_cancels_leases() {
        let mut registry = SessionRegistry::new("epoch");
        registry.register_new("session");
        let mut waiting = populate(&mut registry, "session");
        registry.remove("session");
        assert_waiting(&mut waiting);
        registry.remove("session");
        assert_waiting(&mut waiting);
        assert!(
            registry.state("session").is_some(),
            "materialization retains its owner until its specific result is delivered"
        );
        registry.cancel_resources("session");
        registry.remove("session");
        assert!(registry.state("session").is_none());
        assert!(registry.permission_owners.is_empty());
        assert!(registry.elicitation_owners.is_empty());
        assert!(registry.url_owners.is_empty());
        assert_cancelled(&mut waiting);
    }

    #[test]
    fn replacement_retires_old_resources_and_history_removal_preserves_live_ones() {
        let mut registry = SessionRegistry::new("epoch");
        registry.register_new("session");
        let mut old = populate(&mut registry, "session");
        registry
            .start_attachment(
                "epoch",
                "session",
                "/work",
                "load",
                SessionOperationKind::Load,
            )
            .unwrap();
        assert_cancelled(&mut old);
        assert!(registry.resources("session").unwrap().validation.is_none());
        let mut current = populate(&mut registry, "session");
        registry.remove("session");
        assert_waiting(&mut current);
    }

    #[test]
    fn failed_live_attachment_preserves_waiters_until_explicit_owner_removal() {
        let mut registry = SessionRegistry::new("epoch");
        registry
            .start_attachment(
                "epoch",
                "session",
                "/work",
                "load",
                SessionOperationKind::Load,
            )
            .unwrap();
        let mut waiting = populate(&mut registry, "session");
        registry
            .fail_attachment(
                "epoch",
                "session",
                "load",
                SessionOperationKind::Load,
                json!({}),
            )
            .unwrap();
        assert!(registry.live("session").is_none());
        assert!(registry.state("session").is_some());
        assert_waiting(&mut waiting);
        registry.remove("session");
        assert_waiting(&mut waiting);
        registry.cancel_resources("session");
        registry.remove("session");
        assert_cancelled(&mut waiting);
    }

    #[test]
    fn registry_drop_answers_outstanding_work_instead_of_dropping_senders() {
        let mut registry = SessionRegistry::new("epoch");
        registry.register_new("session");
        let mut waiting = populate(&mut registry, "session");
        drop(registry);
        assert_cancelled(&mut waiting);
    }
}
