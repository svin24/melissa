//! Members' limits on agent tools (DECISIONS 2026-11-28 "Members and admins").
//!
//! A turn a **member** started (their own chat, or a message to a helper given to them) acts
//! within what that member may do (PLAN 6c: an agent never does more for you than you could
//! yourself):
//!
//! - tools that reach other people or the device as a whole ([`REFUSED_FOR_MEMBERS`]) don't
//!   exist for it;
//! - an app the member can't open doesn't exist for it either: a tool naming one is refused,
//!   and the tools that list apps leave it out ([`may_see_app`]);
//! - every confirmation becomes the member's request to the owner and admins: no rule, no
//!   "No permission prompts" and no agent's Full access answers it, and only an owner's or
//!   admin's yes from their own session approves it (`Confirmation::member`).
//!
//! Who is a member, and who may open which app, comes from the web layer ([`PeoplePolicy`]:
//! the login store and the "Who can open it" setting). Without a policy (tests, the host's
//! harness) nothing is limited, as before.

use std::sync::Arc;

/// Who may do what, for the tool registry. Implemented by the web layer.
pub trait PeoplePolicy: Send + Sync {
    /// `person` (an account id) is the owner or an admin. Unknown ids: false.
    fn manages(&self, person: &str) -> bool;
    /// `person` may open app `app` (an app nobody limited: everyone may).
    fn may_open(&self, person: &str, app: &str) -> bool;
    /// A new app was installed for `person` (None: nobody asked for it). A new app starts as
    /// "Only" the person who asked for it (Everyone when nobody did); a setting left behind
    /// by an earlier app of that name is replaced.
    fn app_created(&self, app: &str, person: Option<&str>);
    /// `app` was removed: its setting goes too.
    fn app_removed(&self, app: &str);
    /// The member agent `agent` works for: a member's own chat, or a helper made for a
    /// member. None: it works for the owner or an admin (or for nobody in particular).
    /// Whoever talks to it, and also outside any turn, it acts within that member's reach.
    fn member_of_agent(&self, agent: &str) -> Option<String>;
}

/// Tools that remove an app (its "Who can open it" setting is removed with it).
pub const REMOVES_APP: &[&str] = &["uninstall_app"];

/// Tools a member's turn never has: they reach other people's chats and helpers (the lead
/// agent, other agents, schedules that run later), open the whole device to the network, run
/// commands in an app, or report on every app at once (the cluster's pods by namespace).
pub const REFUSED_FOR_MEMBERS: &[&str] = &[
    "cluster_health",
    "tailscale_status",
    "ask_lead",
    "transfer_file",
    "schedule_job",
    "create_agent",
    "give_agent_job",
    "message_agent",
    "agent_status",
    "list_agents",
    "stop_agent",
    "delete_agent",
    "reassign_workspace",
    "set_app_access",
    "enable_tailscale",
    "app_exec",
];

#[derive(Clone)]
pub(crate) struct Member {
    pub(crate) person: String,
    pub(crate) policy: Arc<dyn PeoplePolicy>,
}

tokio::task_local! {
    /// The member whose turn a tool call runs in (set by `ToolRegistry::call`).
    pub(crate) static MEMBER: Member;
}

/// The member (account id) whose turn the current tool call runs in; None for the owner's,
/// an admin's, and calls nobody asked for.
pub fn member() -> Option<String> {
    MEMBER.try_with(|m| m.person.clone()).ok()
}

/// May the current tool call see app `app`? Always outside a member's turn.
pub fn may_see_app(app: &str) -> bool {
    MEMBER
        .try_with(|m| m.policy.may_open(&m.person, app))
        .unwrap_or(true)
}
