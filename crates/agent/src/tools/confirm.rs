//! Pending confirmations: tool calls waiting for a human to approve or deny them.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::SystemTime,
};

use serde_json::Value;
use tokio::sync::{broadcast, oneshot};

use super::permissions::RuleOffer;
use crate::TaskId;

pub type ConfirmationId = u64;

/// A tool call waiting for a human decision. Shown in the UI's confirmation inbox.
#[derive(Debug, Clone, PartialEq)]
pub struct Confirmation {
    pub id: ConfirmationId,
    pub task: TaskId,
    pub tool: String,
    pub args: Value,
    /// Why the policy asked (e.g. "destructive action").
    pub reason: String,
    pub created: SystemTime,
    /// The rule "Always allow" would save (who asks, the tool, its target). None: the call
    /// cannot become a rule (the user's own calls).
    pub rule: Option<Box<RuleOffer>>,
    /// Only the user's own yes answers this one, for this one call: never an "Always allow"
    /// rule, never No permission prompts (an agent acting on another agent's workspace).
    pub user_only: bool,
    /// The owner's own message the call cites as its reason, verified: their words, one
    /// shortened line ([`super::owner::quote_words`]). Shown to whoever decides ("You asked:
    /// …"); it never decides.
    pub owner_quote: Option<String>,
    /// A member's request (their account id): asked in a turn a member started
    /// ([`crate::people`]). Only an owner's or admin's own yes approves it (never a rule, No
    /// permission prompts or Full access); the member asks for it, withdraws the ask or
    /// declines it.
    pub member: Option<String>,
    /// When the member sent it to the owner and admins ("Ask for approval"); None: not
    /// (or no longer) asked. Only asked requests show in Needs attention.
    pub asked: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    Denied,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }
}

/// A change in the inbox, for live views (the lead agent's event stream, a future UI).
#[derive(Debug, Clone, PartialEq)]
pub enum ConfirmationEvent {
    Requested(Confirmation),
    /// Decided by a human (`Some`) or withdrawn without a decision (`None`: timeout,
    /// cancelled task).
    Resolved {
        id: ConfirmationId,
        verdict: Option<Verdict>,
    },
    /// Still pending, changed: a member asked for it or withdrew the ask.
    Changed(Confirmation),
}

struct Pending {
    info: Confirmation,
    tx: oneshot::Sender<Verdict>,
}

#[derive(Default)]
struct Inner {
    next_id: ConfirmationId,
    pending: BTreeMap<ConfirmationId, Pending>,
    /// Confirmations requested per task since its owner last took the count (usage counters).
    asked: BTreeMap<TaskId, u64>,
}

/// Shared store of pending confirmations. Cheap to clone.
#[derive(Clone)]
pub struct ConfirmationStore {
    inner: Arc<Mutex<Inner>>,
    events: broadcast::Sender<ConfirmationEvent>,
}

impl Default for ConfirmationStore {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            // Slow subscribers lose old events (they see `Lagged`), the store never blocks.
            events: broadcast::channel(256).0,
        }
    }
}

impl ConfirmationStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Live inbox changes from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<ConfirmationEvent> {
        self.events.subscribe()
    }

    /// Register a confirmation; the receiver resolves when a human decides.
    pub fn request(
        &self,
        task: TaskId,
        tool: &str,
        args: &Value,
        reason: &str,
    ) -> (Confirmation, oneshot::Receiver<Verdict>) {
        self.request_with(task, tool, args, reason, None)
    }

    /// [`ConfirmationStore::request`] with the rule "Always allow" would save.
    pub fn request_with(
        &self,
        task: TaskId,
        tool: &str,
        args: &Value,
        reason: &str,
        rule: Option<RuleOffer>,
    ) -> (Confirmation, oneshot::Receiver<Verdict>) {
        self.insert(task, tool, args, reason, rule, false, None, None)
    }

    /// [`ConfirmationStore::request`] that only the user's own yes answers
    /// ([`Confirmation::user_only`]): no rule is offered and No permission prompts skips it.
    pub fn request_user_only(
        &self,
        task: TaskId,
        tool: &str,
        args: &Value,
        reason: &str,
    ) -> (Confirmation, oneshot::Receiver<Verdict>) {
        self.insert(task, tool, args, reason, None, true, None, None)
    }

    /// [`ConfirmationStore::request_with`] (or, `user_only`, [`ConfirmationStore::request_user_only`])
    /// with the verified quote of the owner's message the call cites
    /// ([`Confirmation::owner_quote`]).
    #[allow(clippy::too_many_arguments)]
    pub fn request_quoted(
        &self,
        task: TaskId,
        tool: &str,
        args: &Value,
        reason: &str,
        rule: Option<RuleOffer>,
        user_only: bool,
        quote: Option<String>,
    ) -> (Confirmation, oneshot::Receiver<Verdict>) {
        self.insert(task, tool, args, reason, rule, user_only, quote, None)
    }

    /// A member's request ([`Confirmation::member`]): no rule, user-only, not asked yet.
    pub fn request_member(
        &self,
        task: TaskId,
        tool: &str,
        args: &Value,
        reason: &str,
        member: &str,
    ) -> (Confirmation, oneshot::Receiver<Verdict>) {
        self.insert(
            task,
            tool,
            args,
            reason,
            None,
            true,
            None,
            Some(member.to_string()),
        )
    }

    /// Member `member` sends their request `id` to the owner and admins (`asked`), or takes
    /// the ask back. None: no such pending request of theirs.
    pub fn set_asked(&self, id: ConfirmationId, member: &str, asked: bool) -> Option<Confirmation> {
        let info = {
            let mut inner = lock(&self.inner);
            let p = inner.pending.get_mut(&id)?;
            if p.info.member.as_deref() != Some(member) {
                return None;
            }
            p.info.asked = asked.then(SystemTime::now);
            p.info.clone()
        };
        let _ = self.events.send(ConfirmationEvent::Changed(info.clone()));
        Some(info)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        &self,
        task: TaskId,
        tool: &str,
        args: &Value,
        reason: &str,
        rule: Option<RuleOffer>,
        user_only: bool,
        owner_quote: Option<String>,
        member: Option<String>,
    ) -> (Confirmation, oneshot::Receiver<Verdict>) {
        let (tx, rx) = oneshot::channel();
        let mut inner = lock(&self.inner);
        inner.next_id += 1;
        *inner.asked.entry(task).or_default() += 1;
        let info = Confirmation {
            id: inner.next_id,
            task,
            tool: tool.into(),
            args: args.clone(),
            reason: reason.into(),
            created: SystemTime::now(),
            rule: rule.map(Box::new),
            user_only,
            owner_quote,
            member,
            asked: None,
        };
        inner.pending.insert(
            info.id,
            Pending {
                info: info.clone(),
                tx,
            },
        );
        drop(inner);
        // No subscribers is fine.
        let _ = self.events.send(ConfirmationEvent::Requested(info.clone()));
        (info, rx)
    }

    /// How many confirmations `task` asked for since the last call (then starts again at 0).
    pub fn take_asked(&self, task: TaskId) -> u64 {
        lock(&self.inner).asked.remove(&task).unwrap_or(0)
    }

    /// Pending confirmations, oldest first.
    pub fn pending(&self) -> Vec<Confirmation> {
        lock(&self.inner)
            .pending
            .values()
            .map(|p| p.info.clone())
            .collect()
    }

    /// Record a human decision. Returns the confirmation, or `None` if it no longer exists.
    pub fn resolve(&self, id: ConfirmationId, verdict: Verdict) -> Option<Confirmation> {
        let pending = lock(&self.inner).pending.remove(&id)?;
        // The waiting call may have timed out or been cancelled; then nobody listens.
        let _ = pending.tx.send(verdict);
        let _ = self.events.send(ConfirmationEvent::Resolved {
            id,
            verdict: Some(verdict),
        });
        Some(pending.info)
    }

    /// Drop a confirmation without a decision (timeout or cancelled task).
    pub fn withdraw(&self, id: ConfirmationId) {
        let removed = lock(&self.inner).pending.remove(&id).is_some();
        if removed {
            let _ = self
                .events
                .send(ConfirmationEvent::Resolved { id, verdict: None });
        }
    }

    /// Withdraw every pending confirmation of `task` (its run ended); returns them, oldest
    /// first. Their waiters see the request withdrawn.
    pub fn withdraw_task(&self, task: TaskId) -> Vec<Confirmation> {
        let removed: Vec<Confirmation> = {
            let mut inner = lock(&self.inner);
            let ids: Vec<ConfirmationId> = inner
                .pending
                .values()
                .filter(|p| p.info.task == task)
                .map(|p| p.info.id)
                .collect();
            ids.iter()
                .filter_map(|id| inner.pending.remove(id))
                .map(|p| p.info)
                .collect()
        };
        for c in &removed {
            let _ = self.events.send(ConfirmationEvent::Resolved {
                id: c.id,
                verdict: None,
            });
        }
        removed
    }

    pub fn get(&self, id: ConfirmationId) -> Option<Confirmation> {
        lock(&self.inner).pending.get(&id).map(|p| p.info.clone())
    }
}

fn lock(m: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn approve_wakes_the_waiter() {
        let store = ConfirmationStore::new();
        let (info, rx) = store.request(
            7,
            "remove_app",
            &serde_json::json!({"app": "x"}),
            "destructive",
        );
        assert_eq!(store.pending().len(), 1);
        assert_eq!(
            store.resolve(info.id, Verdict::Approved).unwrap().tool,
            "remove_app"
        );
        assert_eq!(rx.await.unwrap(), Verdict::Approved);
        assert!(store.pending().is_empty());
        assert!(store.resolve(info.id, Verdict::Denied).is_none());
    }

    #[test]
    fn counts_requests_per_task_until_taken() {
        let store = ConfirmationStore::new();
        let _a = store.request(1, "t", &Value::Null, "r");
        let _b = store.request(1, "t", &Value::Null, "r");
        let _c = store.request_user_only(2, "t", &Value::Null, "r");
        assert_eq!(store.take_asked(1), 2);
        assert_eq!(store.take_asked(1), 0, "taken");
        assert_eq!(store.take_asked(2), 1);
        assert_eq!(store.take_asked(3), 0);
    }

    #[tokio::test]
    async fn withdraw_task_takes_back_only_that_tasks_requests() {
        let store = ConfirmationStore::new();
        let mut events = store.subscribe();
        let args = serde_json::json!({});
        let (a, rx_a) = store.request(7, "remove_app", &args, "destructive");
        let (other, _rx_other) = store.request(8, "remove_app", &args, "destructive");
        let (b, rx_b) = store.request(7, "update_app", &args, "unattended");
        let gone: Vec<ConfirmationId> = store.withdraw_task(7).iter().map(|c| c.id).collect();
        assert_eq!(gone, [a.id, b.id]);
        assert!(rx_a.await.is_err() && rx_b.await.is_err(), "no decision");
        assert_eq!(store.pending(), [other]);
        assert!(store.withdraw_task(7).is_empty());
        let mut resolved = Vec::new();
        while let Ok(e) = events.try_recv() {
            if let ConfirmationEvent::Resolved { id, verdict } = e {
                resolved.push((id, verdict));
            }
        }
        assert_eq!(resolved, [(a.id, None), (b.id, None)]);
    }

    #[test]
    fn withdraw_removes_without_decision() {
        let store = ConfirmationStore::new();
        let mut events = store.subscribe();
        let (info, _rx) = store.request(1, "t", &Value::Null, "r");
        store.withdraw(info.id);
        assert!(store.pending().is_empty());
        assert!(matches!(
            events.try_recv(),
            Ok(ConfirmationEvent::Requested(c)) if c.id == info.id
        ));
        assert_eq!(
            events.try_recv(),
            Ok(ConfirmationEvent::Resolved {
                id: info.id,
                verdict: None
            })
        );
        // Withdrawing twice says nothing more.
        store.withdraw(info.id);
        assert!(events.try_recv().is_err());
    }
}
