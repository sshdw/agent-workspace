//! Server-side authorization predicates. Start from deny.

use aw_domain::{
    identity::{Action, CredentialClass, PrincipalKind},
    workspace::Role,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Actor {
    pub kind: PrincipalKind,
    pub class: CredentialClass,
    pub role: Option<Role>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Allow,
    Deny,
}

/// Authorize one action for a resolved actor in a trusted workspace.
pub fn authorize(actor: Actor, action: Action) -> Decision {
    match action {
        Action::SessionSelf => {
            if actor.class == CredentialClass::WebSession && actor.kind == PrincipalKind::Human {
                Decision::Allow
            } else {
                Decision::Deny
            }
        }
        Action::WorkspaceCreate => {
            if actor.class == CredentialClass::WebSession && actor.kind == PrincipalKind::Human {
                Decision::Allow
            } else {
                Decision::Deny
            }
        }
        Action::CredentialsManage => {
            if actor.class != CredentialClass::WebSession || actor.kind != PrincipalKind::Human {
                Decision::Deny
            } else {
                role_decision(actor.role, action)
            }
        }
        Action::AgentsSession => match actor.kind {
            PrincipalKind::Agent => Decision::Allow,
            PrincipalKind::Human => role_decision(actor.role, action),
            PrincipalKind::Service => Decision::Deny,
        },
        Action::MembersManage
        | Action::WorkspaceManage
        | Action::ProjectsManage
        | Action::AgentsRegister
        | Action::AgentsSpawn
        | Action::AgentsControl => {
            if actor.kind != PrincipalKind::Human {
                Decision::Deny
            } else {
                role_decision(actor.role, action)
            }
        }
        Action::WorkspaceRead | Action::ProjectsRead | Action::AgentsRead => {
            role_decision(actor.role, action)
        }
        Action::TasksPause
        | Action::TasksCancel
        | Action::ResourcesOverride
        | Action::ArtifactsDelete
        | Action::RecoveryReconcile
        | Action::AuditRead => {
            if actor.kind != PrincipalKind::Human {
                Decision::Deny
            } else {
                role_decision(actor.role, action)
            }
        }
        Action::TasksRead
        | Action::TasksCreate
        | Action::TasksUpdate
        | Action::TasksAssign
        | Action::TasksArchive
        | Action::TasksClaim
        | Action::TasksRenew
        | Action::TasksCheckpoint
        | Action::TasksHandoff
        | Action::TasksResult
        | Action::RecoveryRead
        | Action::RecoverySalvage
        | Action::EventsRead
        | Action::InboxRead
        | Action::InboxAck
        | Action::MessagesRead
        | Action::MessagesWrite
        | Action::SubscriptionsManage
        | Action::ResourcesRead
        | Action::ResourcesDeclare
        | Action::OperationsRead
        | Action::KnowledgeRead
        | Action::KnowledgePublish
        | Action::KnowledgeApprove
        | Action::ArtifactsRead
        | Action::ArtifactsWrite
        | Action::QuotaRead
        | Action::QuotaReport
        | Action::QuotaManage
        | Action::GitRead
        | Action::GitReport
        | Action::GitManage
        | Action::TasksReview
        | Action::TasksApprove => match actor.kind {
            // Agents are not members. Their owner is evaluated by `task_decision`.
            PrincipalKind::Human => role_decision(actor.role, action),
            PrincipalKind::Agent | PrincipalKind::Service => Decision::Deny,
        },
    }
}

/// Role gate plus bearer ceiling. An agent is allowed only when its owner is.
pub fn task_decision(
    kind: PrincipalKind,
    class: CredentialClass,
    role: Option<Role>,
    owner_role: Option<Role>,
    scopes: &[String],
    action: Action,
) -> Decision {
    if matches!(
        action,
        Action::TasksPause
            | Action::TasksCancel
            | Action::ResourcesOverride
            | Action::ArtifactsDelete
            | Action::RecoveryReconcile
            | Action::AuditRead
    ) && kind != PrincipalKind::Human
    {
        return Decision::Deny;
    }
    let effective = match kind {
        PrincipalKind::Agent => Actor {
            kind: PrincipalKind::Human,
            class,
            role: owner_role,
        },
        PrincipalKind::Human => Actor { kind, class, role },
        PrincipalKind::Service => return Decision::Deny,
    };
    if authorize(effective, action) != Decision::Allow {
        return Decision::Deny;
    }
    if class == CredentialClass::Bearer && !scopes.iter().any(|scope| scope == action.scope()) {
        return Decision::Deny;
    }
    Decision::Allow
}

/// Effective audit/DLQ read authority for a caller in a workspace.
///
/// Humans only: agents and services are always denied. `events.read` never
/// grants `audit.read`. A bearer credential must carry `"audit.read"` in its
/// ceiling and cannot widen a `Member`/`Viewer` role without an active direct
/// `"audit.read"` project grant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuditAccess {
    Denied,
    WorkspaceWide,
    DesignatedProjects,
}

/// Evaluate `audit.read` authority for `listAudit`, `exportAudit`, and `listDeadLetters`.
pub fn audit_access(
    kind: PrincipalKind,
    class: CredentialClass,
    role: Option<Role>,
    bearer_scopes: &[String],
    has_designated_audit_grant: bool,
) -> AuditAccess {
    if kind != PrincipalKind::Human {
        return AuditAccess::Denied;
    }
    let Some(role) = role else {
        return AuditAccess::Denied;
    };
    if class == CredentialClass::Bearer
        && !bearer_scopes
            .iter()
            .any(|scope| scope == Action::AuditRead.scope())
    {
        return AuditAccess::Denied;
    }
    match role {
        Role::Owner | Role::Admin => AuditAccess::WorkspaceWide,
        Role::Member | Role::Viewer => {
            if has_designated_audit_grant {
                AuditAccess::DesignatedProjects
            } else {
                AuditAccess::Denied
            }
        }
    }
}

/// A project grant covers the action, or the broader project read/write scopes.
pub fn grant_covers(scopes: &[String], action: Action) -> bool {
    if action == Action::AuditRead {
        return scopes.iter().any(|scope| scope == action.scope());
    }
    scopes.iter().any(|scope| {
        scope == action.scope()
            || scope == Action::ProjectsManage.scope()
            || (matches!(
                action,
                Action::TasksRead
                    | Action::OperationsRead
                    | Action::ResourcesRead
                    | Action::KnowledgeRead
                    | Action::ArtifactsRead
                    | Action::GitRead
            ) && scope == Action::ProjectsRead.scope())
    })
}

/// Whether `caller_role` may create a service principal with `scopes`.
///
/// Only a workspace owner holds workspace-level service authority without a
/// separate delegation table. Every requested scope must be allowed for a
/// service identity in v1 and within the caller's own role ceiling; human-only,
/// administrative, credential-management, agent-lifecycle, review/approval,
/// audit/DLQ, and unrecognized scopes are denied.
pub fn may_grant_service_scopes(caller_role: Role, scopes: &[String]) -> bool {
    if caller_role != Role::Owner {
        return false;
    }
    scopes
        .iter()
        .all(|scope| service_scope_allowed(caller_role, scope))
}

fn service_scope_allowed(caller_role: Role, scope: &str) -> bool {
    if let Some(action) = Action::from_scope(scope) {
        if !caller_role.allows(action) {
            return false;
        }
        return matches!(
            action,
            Action::WorkspaceRead
                | Action::ProjectsRead
                | Action::AgentsRead
                | Action::TasksRead
                | Action::TasksCreate
                | Action::TasksUpdate
                | Action::TasksAssign
                | Action::TasksArchive
                | Action::TasksClaim
                | Action::TasksRenew
                | Action::TasksCheckpoint
                | Action::TasksHandoff
                | Action::TasksResult
                | Action::RecoveryRead
                | Action::RecoverySalvage
                | Action::EventsRead
                | Action::InboxRead
                | Action::InboxAck
                | Action::MessagesRead
                | Action::MessagesWrite
                | Action::SubscriptionsManage
                | Action::ResourcesRead
                | Action::ResourcesDeclare
                | Action::OperationsRead
                | Action::KnowledgeRead
                | Action::KnowledgePublish
                | Action::ArtifactsRead
                | Action::ArtifactsWrite
                | Action::QuotaRead
                | Action::QuotaReport
                | Action::GitRead
                | Action::GitReport
                | Action::GitManage
        );
    }
    // Contracted service-eligible scopes whose routes are not yet represented in `Action`.
    matches!(scope, "integrations.report")
}

fn role_decision(role: Option<Role>, action: Action) -> Decision {
    match role {
        Some(role) if role.allows(action) => Decision::Allow,
        _ => Decision::Deny,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_is_the_default() {
        let human_cookie = Actor {
            kind: PrincipalKind::Human,
            class: CredentialClass::WebSession,
            role: None,
        };
        assert_eq!(
            authorize(human_cookie, Action::WorkspaceRead),
            Decision::Deny
        );
        assert_eq!(
            authorize(human_cookie, Action::SessionSelf),
            Decision::Allow
        );
        let agent = Actor {
            kind: PrincipalKind::Agent,
            class: CredentialClass::Bearer,
            role: Some(Role::Owner),
        };
        assert_eq!(authorize(agent, Action::MembersManage), Decision::Deny);
        assert_eq!(authorize(agent, Action::AgentsSession), Decision::Allow);
        assert_eq!(authorize(agent, Action::CredentialsManage), Decision::Deny);
        assert_eq!(authorize(agent, Action::TasksClaim), Decision::Deny);
        let member = Some(Role::Member);
        assert_eq!(
            task_decision(
                PrincipalKind::Agent,
                CredentialClass::Bearer,
                None,
                member,
                &["tasks.claim".to_owned()],
                Action::TasksClaim,
            ),
            Decision::Allow
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Agent,
                CredentialClass::Bearer,
                None,
                member,
                &["tasks.read".to_owned()],
                Action::TasksClaim,
            ),
            Decision::Deny
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Agent,
                CredentialClass::Bearer,
                None,
                Some(Role::Owner),
                &["artifacts.delete".to_owned()],
                Action::ArtifactsDelete,
            ),
            Decision::Deny
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Human,
                CredentialClass::WebSession,
                Some(Role::Viewer),
                None,
                &[],
                Action::KnowledgePublish,
            ),
            Decision::Deny
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Human,
                CredentialClass::WebSession,
                Some(Role::Member),
                None,
                &[],
                Action::KnowledgeApprove,
            ),
            Decision::Deny
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Human,
                CredentialClass::WebSession,
                Some(Role::Admin),
                None,
                &[],
                Action::KnowledgeApprove,
            ),
            Decision::Allow
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Human,
                CredentialClass::WebSession,
                Some(Role::Viewer),
                None,
                &[],
                Action::TasksCreate,
            ),
            Decision::Deny
        );
    }

    #[test]
    fn tasks_are_cancelled_by_a_coordinating_person() {
        let decide = |kind, role, action: Action| {
            let (own, owner) = match kind {
                PrincipalKind::Agent => (None, Some(role)),
                _ => (Some(role), None),
            };
            let scopes = [action.scope().to_owned()];
            task_decision(kind, CredentialClass::Bearer, own, owner, &scopes, action)
        };
        for (role, cancel, archive) in [
            (Role::Owner, Decision::Allow, Decision::Allow),
            (Role::Admin, Decision::Allow, Decision::Allow),
            (Role::Member, Decision::Deny, Decision::Allow),
            (Role::Viewer, Decision::Deny, Decision::Deny),
        ] {
            let human = PrincipalKind::Human;
            let agent = PrincipalKind::Agent;
            assert_eq!(decide(human, role, Action::TasksCancel), cancel);
            assert_eq!(decide(agent, role, Action::TasksCancel), Decision::Deny);
            assert_eq!(decide(human, role, Action::TasksArchive), archive);
            assert_eq!(decide(agent, role, Action::TasksArchive), archive);
        }
    }

    #[test]
    fn service_principal_scopes_are_owner_only_and_strictly_bounded() {
        let allowed = [
            "workspace.read",
            "projects.read",
            "tasks.read",
            "tasks.claim",
            "quota.report",
            "git.report",
            "integrations.report",
            "messages.write",
            "recovery.salvage",
        ]
        .map(str::to_owned);
        assert!(may_grant_service_scopes(Role::Owner, &[]));
        assert!(may_grant_service_scopes(Role::Owner, &allowed));
        for role in [Role::Admin, Role::Member, Role::Viewer] {
            assert!(!may_grant_service_scopes(role, &[]));
            assert!(!may_grant_service_scopes(role, &["tasks.read".to_owned()]));
        }
        for forbidden in [
            "session.self",
            "workspace.create",
            "workspace.manage",
            "members.manage",
            "projects.manage",
            "integrations.manage",
            "credentials.manage",
            "agents.register",
            "agents.spawn",
            "agents.session",
            "agents.control",
            "tasks.pause",
            "tasks.cancel",
            "resources.override",
            "artifacts.delete",
            "recovery.reconcile",
            "knowledge.approve",
            "tasks.review",
            "tasks.approve",
            "quota.manage",
            "events.redrive",
            "audit.read",
            "secrets.read",
            "production.deploy",
            "unknown.scope",
        ] {
            assert!(
                !may_grant_service_scopes(Role::Owner, &[forbidden.to_owned()]),
                "scope must be denied for service principals: {forbidden}"
            );
        }
    }

    #[test]
    fn salvage_proposal_allows_agent_with_scope_while_decision_is_human_only() {
        let salvage_scope = ["recovery.salvage".to_owned()];
        let reconcile_scope = ["recovery.reconcile".to_owned()];
        assert_eq!(
            task_decision(
                PrincipalKind::Agent,
                CredentialClass::Bearer,
                None,
                Some(Role::Member),
                &salvage_scope,
                Action::RecoverySalvage,
            ),
            Decision::Allow
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Human,
                CredentialClass::WebSession,
                Some(Role::Viewer),
                None,
                &[],
                Action::RecoverySalvage,
            ),
            Decision::Deny
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Agent,
                CredentialClass::Bearer,
                None,
                Some(Role::Owner),
                &reconcile_scope,
                Action::RecoveryReconcile,
            ),
            Decision::Deny
        );
        assert_eq!(
            task_decision(
                PrincipalKind::Human,
                CredentialClass::WebSession,
                Some(Role::Member),
                None,
                &[],
                Action::RecoveryReconcile,
            ),
            Decision::Allow
        );
    }

    #[test]
    fn audit_access_enforces_human_role_bearer_and_designated_auditor_matrix() {
        let audit = ["audit.read".to_owned()];
        let events = ["events.read".to_owned()];
        let empty: [String; 0] = [];

        // WebSession Owner/Admin: workspace-wide regardless of project grants.
        for role in [Role::Owner, Role::Admin] {
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::WebSession,
                    Some(role),
                    &empty,
                    false,
                ),
                AuditAccess::WorkspaceWide
            );
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::Bearer,
                    Some(role),
                    &audit,
                    false,
                ),
                AuditAccess::WorkspaceWide
            );
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::Bearer,
                    Some(role),
                    &events,
                    true,
                ),
                AuditAccess::Denied
            );
        }

        // Member/Viewer: denied without active direct audit.read project grant;
        // designated-projects only when grant is present, and bearer still requires audit.read.
        for role in [Role::Member, Role::Viewer] {
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::WebSession,
                    Some(role),
                    &empty,
                    false,
                ),
                AuditAccess::Denied
            );
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::WebSession,
                    Some(role),
                    &empty,
                    true,
                ),
                AuditAccess::DesignatedProjects
            );
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::Bearer,
                    Some(role),
                    &audit,
                    false,
                ),
                AuditAccess::Denied
            );
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::Bearer,
                    Some(role),
                    &events,
                    true,
                ),
                AuditAccess::Denied
            );
            assert_eq!(
                audit_access(
                    PrincipalKind::Human,
                    CredentialClass::Bearer,
                    Some(role),
                    &audit,
                    true,
                ),
                AuditAccess::DesignatedProjects
            );
        }

        // Agents and services are always denied, even with audit.read scopes or grants.
        for kind in [PrincipalKind::Agent, PrincipalKind::Service] {
            assert_eq!(
                audit_access(
                    kind,
                    CredentialClass::Bearer,
                    Some(Role::Owner),
                    &audit,
                    true
                ),
                AuditAccess::Denied
            );
            assert_eq!(
                audit_access(
                    kind,
                    CredentialClass::WebSession,
                    Some(Role::Owner),
                    &empty,
                    true
                ),
                AuditAccess::Denied
            );
        }

        // No active role is always denied.
        assert_eq!(
            audit_access(
                PrincipalKind::Human,
                CredentialClass::WebSession,
                None,
                &empty,
                true,
            ),
            AuditAccess::Denied
        );

        // grant_covers never lets projects.manage or events.read imply audit.read.
        assert!(grant_covers(&audit, Action::AuditRead));
        assert!(!grant_covers(&events, Action::AuditRead));
        assert!(!grant_covers(
            &["projects.manage".to_owned(), "projects.read".to_owned()],
            Action::AuditRead
        ));
    }
}
