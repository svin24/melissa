//! Members' turns through the registry ([`crate::people`]): tools they never have, apps they
//! can't open, and every change as a request that only the owner or an admin answers.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{json, Value};

use super::*;
use crate::people::PeoplePolicy;
use crate::test_support::TestTool;

const ADA: &str = "d-0a1b2c3d.a1";
/// A helper made for the member `p-sam`.
const SAMS: &str = "d-0a1b2c3d.a2";

/// `p-owner` and `p-admin` manage; `p-sam` is a member who may open `nextcloud` only.
#[derive(Default)]
struct Policy {
    created: Mutex<Vec<(String, Option<String>)>>,
    removed: Mutex<Vec<String>>,
}

impl PeoplePolicy for Policy {
    fn manages(&self, person: &str) -> bool {
        matches!(person, "p-owner" | "p-admin")
    }
    fn may_open(&self, person: &str, app: &str) -> bool {
        self.manages(person) || app == "nextcloud" || app == "new-app"
    }
    fn app_created(&self, app: &str, person: Option<&str>) {
        self.created
            .lock()
            .unwrap()
            .push((app.into(), person.map(str::to_string)));
    }
    fn app_removed(&self, app: &str) {
        self.removed.lock().unwrap().push(app.into());
    }
    fn member_of_agent(&self, agent: &str) -> Option<String> {
        (agent == SAMS).then(|| "p-sam".to_string())
    }
}

fn app_tool(name: &'static str, effect: Effect, access: Access) -> Arc<dyn Tool> {
    TestTool::new(name)
        .effect(effect)
        .target(Target {
            kind: ResourceKind::Workspace,
            arg: "app",
            access,
            verb: "touch",
        })
        .reply(|_| json!("done"))
        .arc()
}

/// Every existing app is Ada's (the helper whose turns these are); others don't exist yet.
struct Owners;
impl ResourceOwners for Owners {
    fn owner<'a>(
        &'a self,
        _: ResourceKind,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Owner>, String>> {
        let owner = matches!(name, "nextcloud" | "minecraft").then(|| Owner::Agent(ADA.into()));
        Box::pin(async move { Ok(owner) })
    }
}

fn registry() -> (ToolRegistry, Arc<Policy>) {
    let reg = ToolRegistry::new(
        vec![
            app_tool("app_status", Effect::None, Access::Read),
            app_tool("start_app", Effect::Reversible, Access::Change),
            app_tool("deploy_app", Effect::Deploy, Access::Create),
            app_tool("uninstall_app", Effect::Destructive, Access::Change),
            TestTool::new("ask_lead").reply(|_| json!("ok")).arc(),
        ],
        None,
    )
    .with_owners(Arc::new(Owners))
    .with_confirm_timeout(Duration::from_secs(10));
    let policy = Arc::new(Policy::default());
    reg.set_people(policy.clone());
    (reg, policy)
}

/// The helper's context in a turn `person` started (Full access on, as a developer might).
fn turn(person: &str) -> TaskContext {
    TaskContext {
        scope: Scope::Agent { id: ADA.into() },
        person: Some(person.into()),
        attended: true,
        preapproved: BTreeSet::from(["start_app".to_string()]),
        ..TaskContext::default()
    }
}

async fn pending(reg: &ToolRegistry) -> Confirmation {
    for _ in 0..10_000 {
        if let Some(c) = reg.confirmations().pending().pop() {
            return c;
        }
        tokio::task::yield_now().await;
    }
    panic!("expected a pending confirmation");
}

fn spawn(
    reg: &ToolRegistry,
    person: &'static str,
    tool: &'static str,
    args: Value,
) -> tokio::task::JoinHandle<Result<Value, ToolError>> {
    let reg = reg.clone();
    tokio::spawn(async move { reg.call(3, &mut turn(person), tool, args).await })
}

#[tokio::test]
async fn a_members_turn_has_no_reach_beyond_their_apps() {
    let (reg, _) = registry();
    let mut ctx = turn("p-sam");
    // Tools that reach other people's chats don't exist for it.
    assert!(matches!(
        reg.call(3, &mut ctx, "ask_lead", json!({})).await,
        Err(ToolError::UnknownTool(_))
    ));
    // An app they can't open doesn't either, even to read.
    assert!(matches!(
        reg.call(3, &mut ctx, "app_status", json!({"app": "minecraft"}))
            .await,
        Err(ToolError::Refused(m)) if m.contains("no app `minecraft`")
    ));
    // Their own app reads without asking.
    assert_eq!(
        reg.call(3, &mut ctx, "app_status", json!({"app": "nextcloud"}))
            .await
            .unwrap(),
        json!("done")
    );
    // The owner's turn is not limited.
    let mut owner = turn("p-owner");
    assert!(reg
        .call(3, &mut owner, "app_status", json!({"app": "minecraft"}))
        .await
        .is_ok());
    assert!(reg.call(3, &mut owner, "ask_lead", json!({})).await.is_ok());
}

/// A helper made for a member acts within that member's reach also outside any turn (an MCP
/// call with nobody's message behind it), and no standing permission answers its changes.
#[tokio::test]
async fn a_members_helper_is_limited_outside_a_turn_too() {
    let (reg, _) = registry();
    reg.set_bypass(true).unwrap();
    let ctx = || TaskContext {
        scope: Scope::Agent { id: SAMS.into() },
        person: None,
        attended: true,
        preapproved: BTreeSet::from(["start_app".to_string()]),
        ..TaskContext::default()
    };
    assert!(matches!(
        reg.call(3, &mut ctx(), "ask_lead", json!({})).await,
        Err(ToolError::UnknownTool(_))
    ));
    assert!(matches!(
        reg.call(3, &mut ctx(), "app_status", json!({"app": "minecraft"}))
            .await,
        Err(ToolError::Refused(_))
    ));
    let call = {
        let reg = reg.clone();
        tokio::spawn(async move {
            reg.call(3, &mut ctx(), "start_app", json!({"app": "nextcloud"}))
                .await
        })
    };
    let c = pending(&reg).await;
    assert_eq!(c.member.as_deref(), Some("p-sam"));
    assert!(c.user_only && c.rule.is_none(), "{c:?}");
    assert!(
        reg.set_bypass(true).unwrap().is_empty(),
        "the bypass skips it"
    );
    reg.confirmations().resolve(c.id, Verdict::Denied);
    assert!(call.await.unwrap().is_err());
    // The same agent's own permission prompts (its sandbox) are a member's request too.
    assert_eq!(
        reg.member_for(None, &Scope::Agent { id: SAMS.into() })
            .as_deref(),
        Some("p-sam")
    );
    assert_eq!(reg.member_for(None, &Scope::Agent { id: ADA.into() }), None);
}

/// Every change in a member's turn waits for an owner's or admin's own yes: never a rule, the
/// bypass or pre-approval; the member asks for it and may take the ask back.
#[tokio::test]
async fn a_members_change_is_a_request_no_standing_permission_answers() {
    let (reg, _) = registry();
    reg.set_bypass(true).unwrap();
    let call = spawn(&reg, "p-sam", "start_app", json!({"app": "nextcloud"}));
    let c = pending(&reg).await;
    assert_eq!(c.member.as_deref(), Some("p-sam"));
    assert!(
        c.user_only && c.rule.is_none() && c.asked.is_none(),
        "{c:?}"
    );
    assert_eq!(c.reason, MEMBER_ASKS);
    assert!(matches!(
        reg.always_allow(c.id),
        Err(AlwaysAllowError::NotOffered)
    ));
    assert!(
        reg.set_bypass(true).unwrap().is_empty(),
        "the bypass skips it"
    );

    // Only the member themselves asks or withdraws.
    assert!(reg.confirmations().set_asked(c.id, "p-kim", true).is_none());
    let asked = reg.confirmations().set_asked(c.id, "p-sam", true).unwrap();
    assert!(asked.asked.is_some());
    let back = reg.confirmations().set_asked(c.id, "p-sam", false).unwrap();
    assert!(back.asked.is_none());

    reg.confirmations().resolve(c.id, Verdict::Approved);
    assert_eq!(call.await.unwrap().unwrap(), json!("done"));
}

#[tokio::test]
async fn a_new_app_starts_as_only_the_person_who_asked() {
    let (reg, policy) = registry();
    let call = spawn(&reg, "p-sam", "deploy_app", json!({"app": "new-app"}));
    let c = pending(&reg).await;
    assert_eq!(c.member.as_deref(), Some("p-sam"));
    reg.confirmations().resolve(c.id, Verdict::Approved);
    call.await.unwrap().unwrap();
    let owner = spawn(&reg, "p-owner", "deploy_app", json!({"app": "other"}));
    let c = pending(&reg).await;
    assert!(c.member.is_none());
    reg.confirmations().resolve(c.id, Verdict::Approved);
    owner.await.unwrap().unwrap();
    assert_eq!(
        *policy.created.lock().unwrap(),
        [
            ("new-app".to_string(), Some("p-sam".to_string())),
            ("other".to_string(), Some("p-owner".to_string()))
        ]
    );
}

/// Installing over an app that exists keeps its "Who can open it"; uninstalling removes it.
#[tokio::test]
async fn only_a_new_app_gets_a_setting_and_an_uninstall_removes_it() {
    let (reg, policy) = registry();
    let over = spawn(&reg, "p-owner", "deploy_app", json!({"app": "nextcloud"}));
    let c = pending(&reg).await;
    reg.confirmations().resolve(c.id, Verdict::Approved);
    over.await.unwrap().unwrap();
    assert!(policy.created.lock().unwrap().is_empty());
    let gone = spawn(
        &reg,
        "p-owner",
        "uninstall_app",
        json!({"app": "nextcloud"}),
    );
    let c = pending(&reg).await;
    reg.confirmations().resolve(c.id, Verdict::Approved);
    gone.await.unwrap().unwrap();
    assert_eq!(*policy.removed.lock().unwrap(), ["nextcloud".to_string()]);
}
