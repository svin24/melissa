//! What a member may reach (DECISIONS 2026-11-28 "Members and admins"), for the sign-in gate
//! ([`crate::auth::MemberScope`]) and for the agents' tools
//! ([`melissa_agent::people::PeoplePolicy`]). The owner and admins reach everything; a member
//! reaches their own chat with Melissa, the helpers made for them, and the apps "Who can open
//! it" gives them.

use melissa_agent::lead::Lead;
use melissa_auth::Auth;
use melissa_settings::app_people::AppPeople;

/// The roles from the login store, the apps' settings, the agents' registry.
#[derive(Clone)]
pub(crate) struct People {
    pub(crate) auth: Auth,
    pub(crate) apps: AppPeople,
    pub(crate) lead: Lead,
}

impl People {
    /// `person` is the owner or an admin. "host" (the box's own CLI socket) acts as the owner.
    pub(crate) fn manages(&self, person: &str) -> bool {
        person == "host" || self.auth.role_of(person).is_some_and(|r| r.manages())
    }
}

impl crate::auth::MemberScope for People {
    fn may_use_agent(&self, person: &str, key: &str) -> bool {
        // Melissa's own chat (the lead agent's) is the household's; never a member's.
        if self.lead.agents().registry().is_lead(key) {
            return false;
        }
        match self.lead.agents().registry().resolve(key) {
            Ok(a) => match &a.personal {
                Some(p) => p == person,
                None => a.creator.as_deref() == Some(person),
            },
            Err(_) => false,
        }
    }

    fn may_open_app(&self, person: &str, app: &str) -> bool {
        self.apps.lets(person, app)
    }
}

impl melissa_agent::people::PeoplePolicy for People {
    fn manages(&self, person: &str) -> bool {
        People::manages(self, person)
    }

    fn may_open(&self, person: &str, app: &str) -> bool {
        self.apps.lets(person, app)
    }

    fn app_created(&self, app: &str, person: Option<&str>) {
        if let Err(e) = self.apps.created(app, person) {
            tracing::warn!("who can open {app}: {e}");
        }
    }

    fn member_of_agent(&self, agent: &str) -> Option<String> {
        let a = self.lead.agents().registry().get(agent)?;
        let person = a.personal.or(a.creator)?;
        // Only a known member's: a creator can also be "lead", "ui" or the owner.
        (self.auth.role_of(&person) == Some(melissa_auth::Role::Member)).then_some(person)
    }

    fn app_removed(&self, app: &str) {
        if let Err(e) = self.apps.removed(app) {
            tracing::warn!("who can open {app}: {e}");
        }
    }
}
