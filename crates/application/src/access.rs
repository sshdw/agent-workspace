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
        | Action::AgentsSpawn => {
            if actor.kind != PrincipalKind::Human {
                Decision::Deny
            } else {
                role_decision(actor.role, action)
            }
        }
        Action::WorkspaceRead | Action::ProjectsRead | Action::AgentsRead => {
            role_decision(actor.role, action)
        }
    }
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
    }
}
