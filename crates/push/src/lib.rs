#![forbid(unsafe_code)]
//! Web Push for Melissa's alerts (owner, 2026-11-28; docs/PLAN.md Q83): browser notifications
//! that arrive with every Melissa tab closed.
//!
//! - **Keys**: this Melissa's VAPID key (RFC 8292, P-256) is made at first use in
//!   `<state>/push/vapid.pk8` (0600) and never leaves the device; browsers get its public half.
//! - **Subscriptions**: per person (account id) and per browser (its push endpoint), in
//!   `<state>/push/subscriptions.json` (0600, melissa-statefile), at most [`MAX_PER_USER`] per
//!   person. Off until someone turns them on in Settings → Account on that browser.
//! - **Sending**: the message is encrypted for the browser (RFC 8291, `aes128gcm`), so the
//!   push service only carries it. It holds a short title, one sentence and the page a click
//!   opens ([`Notice`]): never secrets, file names or chat text (lock screens show it).
//!   Only to the browser vendors' push services ([`transport::ALLOWED_HOSTS`]); a browser the
//!   service no longer knows (404/410) is forgotten.
//!
//! Crypto is `ring` (already in the build through rustls): ECDH and ECDSA on P-256, HMAC-SHA256
//! for HKDF, AES-128-GCM.

pub mod ece;
pub mod transport;
pub mod vapid;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use melissa_statefile::JsonFormat;
use serde::{Deserialize, Serialize};

pub use transport::{Outgoing, Transport};

/// Browsers per person.
pub const MAX_PER_USER: usize = 10;
/// The VAPID `sub` claim: how a push service can reach whoever runs the sender. Every Melissa
/// sends the project's public page (Apple and Mozilla require a `mailto:` or `https:` URL); no
/// personal data.
pub const SUBJECT: &str = "https://github.com/svin24/melissa";
/// How long a push service keeps a message for a browser that is offline (one day).
pub const TTL_SECS: u32 = 24 * 3600;
const MAX_TITLE: usize = 80;
const MAX_BODY: usize = 200;
const MAX_URL: usize = 300;
const MAX_LABEL: usize = 60;
const MAX_TAG: usize = 64;

static SUBSCRIPTIONS: JsonFormat = JsonFormat {
    name: "push subscriptions",
    current: 1,
    migrations: &[],
    v1_marker: true,
};

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("not a push service Melissa may send to")]
    NotAllowed,
    #[error("the browser's subscription is not valid ({0})")]
    BadSubscription(&'static str),
    #[error("the message is too large")]
    TooLarge,
    #[error("the notification is not valid ({0})")]
    BadNotice(&'static str),
    #[error("encryption failed ({0})")]
    Crypto(&'static str),
    #[error("{0}")]
    Io(String),
    #[error("this browser has no notifications from Melissa")]
    NotSubscribed,
    #[error("the push service refused it (HTTP {0})")]
    Refused(u16),
    /// The browser's endpoint is saved for another person (a shared browser): they turn it
    /// off first. Never moved silently, so nobody takes over another person's notifications.
    #[error("notifications on this browser are on for another person")]
    OtherPerson,
    /// A test to this browser went out in the last [`TEST_EVERY`].
    #[error("a test notification was just sent to this browser")]
    TooSoon,
}

/// At most one test notification per browser this often.
pub const TEST_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
/// A notification goes to every browser at once; what hasn't answered by then is dropped.
pub const NOTIFY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// A browser's subscription as `PushSubscription.toJSON()` gives it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Subscription {
    pub endpoint: String,
    pub keys: SubscriptionKeys,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SubscriptionKeys {
    /// The browser's P-256 public key, base64url.
    pub p256dh: String,
    /// 16 random bytes, base64url.
    pub auth: String,
}

/// One saved browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stored {
    user: String,
    endpoint: String,
    p256dh: String,
    auth: String,
    /// "Firefox on Linux": which browser, for people (no identifiers).
    #[serde(default)]
    label: String,
    /// Unix seconds.
    created: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    subscriptions: Vec<Stored>,
}

/// What a notification says. Titles and bodies are short plain text; `url` is a page of
/// this Melissa (`/attention`), opened on click.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notice {
    pub title: String,
    pub body: String,
    pub url: String,
    /// Notifications with the same tag replace each other on the device.
    pub tag: String,
}

impl Notice {
    pub fn new(
        title: impl Into<String>,
        body: impl Into<String>,
        url: impl Into<String>,
        tag: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            url: url.into(),
            tag: tag.into(),
        }
    }

    /// The test notification of Settings → Account.
    pub fn test() -> Self {
        Self::new(
            "Notifications work",
            "This is a test from Melissa.",
            "/settings/account",
            "melissa-test",
        )
    }

    /// Checked and trimmed: plain one-line text, a same-origin path.
    fn checked(&self) -> Result<Self, PushError> {
        let url = self.url.trim();
        let url_ok = url.starts_with('/')
            && !url.starts_with("//")
            && url.len() <= MAX_URL
            && !url.contains('\\')
            && url.bytes().all(|b| b.is_ascii_graphic());
        if !url_ok {
            return Err(PushError::BadNotice("url"));
        }
        let title = clean(&self.title, MAX_TITLE);
        if title.is_empty() {
            return Err(PushError::BadNotice("title"));
        }
        Ok(Self {
            title,
            body: clean(&self.body, MAX_BODY),
            url: url.to_string(),
            tag: clean(&self.tag, MAX_TAG),
        })
    }
}

/// One line, no control characters, at most `max` characters (an ellipsis when cut).
fn clean(s: &str, max: usize) -> String {
    let one: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = one.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        let mut cut: String = one.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Web Push for this Melissa. Cheap to clone.
#[derive(Clone)]
pub struct PushService {
    inner: Arc<Inner>,
}

struct Inner {
    vapid: vapid::Vapid,
    path: PathBuf,
    subs: Mutex<Vec<Stored>>,
    transport: Arc<dyn Transport>,
    /// The file was written by a newer Melissa: read, never saved over.
    read_only: bool,
    /// When each browser (endpoint) last got a test notification ([`TEST_EVERY`]).
    tests: Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

impl std::fmt::Debug for PushService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushService")
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

impl PushService {
    /// Open (or start) the push state in `dir` (`<state>/push`), sending over HTTPS.
    pub fn open(dir: &Path) -> Result<Self, PushError> {
        Self::with_transport(dir, Arc::new(transport::Https::new()?))
    }

    /// [`PushService::open`] with another transport (tests).
    pub fn with_transport(dir: &Path, transport: Arc<dyn Transport>) -> Result<Self, PushError> {
        let vapid = vapid::Vapid::load_or_create(&dir.join("vapid.pk8"))?;
        let path = dir.join("subscriptions.json");
        let (subs, read_only) = match melissa_statefile::read_json::<File>(&path, &SUBSCRIPTIONS) {
            Ok(Some(l)) => (l.value.subscriptions, l.read_only),
            Ok(None) => (Vec::new(), false),
            Err(e) => return Err(PushError::Io(e.to_string())),
        };
        Ok(Self {
            inner: Arc::new(Inner {
                vapid,
                path,
                subs: Mutex::new(subs),
                transport,
                read_only,
                tests: Mutex::default(),
            }),
        })
    }

    /// The VAPID public key for `pushManager.subscribe` (`applicationServerKey`).
    pub fn public_key(&self) -> String {
        self.inner.vapid.public_key()
    }

    fn subs(&self) -> MutexGuard<'_, Vec<Stored>> {
        // A panic while holding the lock leaves a valid list: keep using it.
        self.inner
            .subs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn save(&self, subs: &[Stored]) -> Result<(), PushError> {
        if self.inner.read_only {
            return Err(PushError::Io(
                "push subscriptions were saved by a newer Melissa; not changed".into(),
            ));
        }
        let file = File {
            subscriptions: subs.to_vec(),
        };
        melissa_statefile::save_json(&self.inner.path, &SUBSCRIPTIONS, &file, true)
            .map_err(|e| PushError::Io(e.to_string()))
    }

    /// Save `sub` for `user` (`label`: which browser, for people). The same browser again
    /// replaces its entry; the oldest goes past [`MAX_PER_USER`].
    pub fn subscribe(&self, user: &str, sub: Subscription, label: &str) -> Result<(), PushError> {
        transport::check_endpoint(&sub.endpoint)?;
        let p256dh = URL_SAFE_NO_PAD
            .decode(sub.keys.p256dh.trim_end_matches('='))
            .map_err(|_| PushError::BadSubscription("p256dh"))?;
        let auth = URL_SAFE_NO_PAD
            .decode(sub.keys.auth.trim_end_matches('='))
            .map_err(|_| PushError::BadSubscription("auth"))?;
        if p256dh.len() != 65 || p256dh[0] != 4 {
            return Err(PushError::BadSubscription("p256dh"));
        }
        if auth.len() != 16 {
            return Err(PushError::BadSubscription("auth"));
        }
        if user.is_empty() {
            return Err(PushError::BadSubscription("user"));
        }
        let mut subs = self.subs();
        // One browser belongs to one person; the same person again replaces their entry.
        if subs
            .iter()
            .any(|s| s.endpoint == sub.endpoint && s.user != user)
        {
            return Err(PushError::OtherPerson);
        }
        let mut next = subs.clone();
        next.retain(|s| s.endpoint != sub.endpoint);
        next.push(Stored {
            user: user.to_string(),
            endpoint: sub.endpoint,
            p256dh: URL_SAFE_NO_PAD.encode(p256dh),
            auth: URL_SAFE_NO_PAD.encode(auth),
            label: clean(label, MAX_LABEL),
            created: now(),
        });
        let mine = next.iter().filter(|s| s.user == user).count();
        if mine > MAX_PER_USER {
            let oldest = next
                .iter()
                .enumerate()
                .filter(|(_, s)| s.user == user)
                .min_by_key(|(_, s)| s.created)
                .map(|(i, _)| i);
            if let Some(i) = oldest {
                next.remove(i);
            }
        }
        self.save(&next)?;
        *subs = next;
        Ok(())
    }

    /// Forget `user`'s browser at `endpoint`; whether it was there.
    pub fn unsubscribe(&self, user: &str, endpoint: &str) -> Result<bool, PushError> {
        let mut subs = self.subs();
        let before = subs.len();
        let next: Vec<Stored> = subs
            .iter()
            .filter(|s| !(s.user == user && s.endpoint == endpoint))
            .cloned()
            .collect();
        if next.len() == before {
            return Ok(false);
        }
        self.save(&next)?;
        *subs = next;
        Ok(true)
    }

    /// Forget every browser of `user` (a removed account).
    pub fn forget_user(&self, user: &str) -> Result<(), PushError> {
        let mut subs = self.subs();
        if !subs.iter().any(|s| s.user == user) {
            return Ok(());
        }
        let next: Vec<Stored> = subs.iter().filter(|s| s.user != user).cloned().collect();
        self.save(&next)?;
        *subs = next;
        Ok(())
    }

    /// `user` gets notifications on the browser at `endpoint`.
    pub fn is_subscribed(&self, user: &str, endpoint: &str) -> bool {
        self.subs()
            .iter()
            .any(|s| s.user == user && s.endpoint == endpoint)
    }

    /// How many browsers `user` has turned notifications on for.
    pub fn devices(&self, user: &str) -> usize {
        self.subs().iter().filter(|s| s.user == user).count()
    }

    /// Send `notice` to every browser of `users` at once; how many took it within
    /// [`NOTIFY_DEADLINE`] (the rest are dropped). Failures are logged (without the endpoint);
    /// browsers the push service no longer knows are forgotten.
    pub async fn notify(&self, users: &[String], notice: &Notice) -> usize {
        let mut sends = tokio::task::JoinSet::new();
        for s in self.subs().iter().filter(|s| users.contains(&s.user)) {
            let (me, s, notice) = (self.clone(), s.clone(), notice.clone());
            sends.spawn(async move {
                let r = me.send_to(&s, &notice).await;
                if let Err(e) = &r {
                    tracing::warn!(service = %origin_of(&s.endpoint), "push not sent: {e}");
                }
                r.is_ok()
            });
        }
        let mut sent = 0;
        let all = async {
            while let Some(done) = sends.join_next().await {
                sent += usize::from(matches!(done, Ok(true)));
            }
        };
        if tokio::time::timeout(NOTIFY_DEADLINE, all).await.is_err() {
            tracing::warn!("push: some browsers not reached within the deadline");
        }
        // Dropping the set cancels what is still running.
        sent
    }

    /// The test notification to `user`'s browser at `endpoint`.
    pub async fn send_test(&self, user: &str, endpoint: &str) -> Result<(), PushError> {
        let target = self
            .subs()
            .iter()
            .find(|s| s.user == user && s.endpoint == endpoint)
            .cloned()
            .ok_or(PushError::NotSubscribed)?;
        {
            let mut tests = self
                .inner
                .tests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = std::time::Instant::now();
            tests.retain(|_, at| now.duration_since(*at) < TEST_EVERY);
            if tests.contains_key(endpoint) {
                return Err(PushError::TooSoon);
            }
            tests.insert(endpoint.to_string(), now);
        }
        self.send_to(&target, &Notice::test()).await
    }

    async fn send_to(&self, s: &Stored, notice: &Notice) -> Result<(), PushError> {
        let notice = notice.checked()?;
        let audience = transport::check_endpoint(&s.endpoint)?;
        let p256dh = URL_SAFE_NO_PAD
            .decode(&s.p256dh)
            .map_err(|_| PushError::BadSubscription("p256dh"))?;
        let auth = URL_SAFE_NO_PAD
            .decode(&s.auth)
            .map_err(|_| PushError::BadSubscription("auth"))?;
        let payload = serde_json::to_vec(&notice).map_err(|_| PushError::BadNotice("json"))?;
        let body = ece::encrypt(&p256dh, &auth, &payload)?;
        let authorization = self.inner.vapid.authorization(&audience, SUBJECT, now())?;
        let status = self
            .inner
            .transport
            .send(Outgoing {
                endpoint: s.endpoint.clone(),
                authorization,
                body,
                ttl: TTL_SECS,
                urgency: "normal",
            })
            .await?;
        match status {
            200..=299 => Ok(()),
            404 | 410 => {
                // The browser unsubscribed or the subscription expired.
                if let Err(e) = self.unsubscribe(&s.user, &s.endpoint) {
                    tracing::warn!("forgetting an expired push subscription: {e}");
                }
                Err(PushError::Refused(status))
            }
            other => Err(PushError::Refused(other)),
        }
    }
}

/// `https://host` of an endpoint, for log lines (the path identifies the browser).
fn origin_of(endpoint: &str) -> String {
    transport::check_endpoint(endpoint).unwrap_or_else(|_| "?".into())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use ring::{agreement, rand::SystemRandom};

    use super::*;

    #[derive(Default)]
    struct Fake {
        sent: Mutex<Vec<Outgoing>>,
        status: Mutex<u16>,
    }

    impl Transport for Fake {
        fn send(
            &self,
            msg: Outgoing,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u16, PushError>> + Send + '_>>
        {
            Box::pin(async move {
                self.sent.lock().unwrap().push(msg);
                Ok(*self.status.lock().unwrap())
            })
        }
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("melissa-push-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        d
    }

    fn browser(n: u32) -> Subscription {
        let rng = SystemRandom::new();
        let k = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        Subscription {
            endpoint: format!("https://fcm.googleapis.com/fcm/send/{n}"),
            keys: SubscriptionKeys {
                p256dh: URL_SAFE_NO_PAD.encode(k.compute_public_key().unwrap().as_ref()),
                auth: URL_SAFE_NO_PAD.encode([n as u8; 16]),
            },
        }
    }

    #[tokio::test]
    async fn subscriptions_are_per_person_and_device_and_kept_private() {
        let d = dir("store");
        let fake = Arc::new(Fake::default());
        *fake.status.lock().unwrap() = 201;
        let push = PushService::with_transport(&d, fake.clone()).unwrap();
        push.subscribe("ada", browser(1), "Firefox on Linux")
            .unwrap();
        push.subscribe("ada", browser(2), "Safari").unwrap();
        push.subscribe("bob", browser(3), "Chrome").unwrap();
        assert!(push.is_subscribed("ada", &browser(1).endpoint));
        assert!(!push.is_subscribed("bob", &browser(1).endpoint));
        assert_eq!(push.devices("ada"), 2);
        let mode = std::fs::metadata(d.join("subscriptions.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        // Kept across a restart.
        let again = PushService::with_transport(&d, fake.clone()).unwrap();
        assert_eq!(again.devices("ada"), 2);
        assert_eq!(again.public_key(), push.public_key());

        // Only ada's browsers get ada's notice; the body is encrypted, the header is VAPID.
        let n = push
            .notify(
                &["ada".into()],
                &Notice::new(
                    "Photos stopped",
                    "It didn't start again.",
                    "/attention",
                    "app-photos",
                ),
            )
            .await;
        assert_eq!(n, 2);
        let sent = fake.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert!(sent[0].authorization.starts_with("vapid t="));
        assert!(!String::from_utf8_lossy(&sent[0].body).contains("Photos"));

        // The cap: the oldest goes.
        for i in 10..(10 + MAX_PER_USER as u32) {
            push.subscribe("ada", browser(i), "x").unwrap();
        }
        assert_eq!(push.devices("ada"), MAX_PER_USER);
        assert_eq!(push.devices("bob"), 1);

        assert!(push.unsubscribe("bob", &browser(3).endpoint).unwrap());
        assert!(!push.unsubscribe("bob", &browser(3).endpoint).unwrap());
        std::fs::remove_dir_all(&d).ok();
    }

    #[tokio::test]
    async fn a_browser_stays_with_its_person_and_tests_are_spaced() {
        let d = dir("conflict");
        let fake = Arc::new(Fake::default());
        *fake.status.lock().unwrap() = 201;
        let push = PushService::with_transport(&d, fake.clone()).unwrap();
        push.subscribe("ada", browser(1), "x").unwrap();
        // The same person again: replaced, fine. Another person: refused, ada keeps it.
        push.subscribe("ada", browser(1), "x").unwrap();
        assert!(matches!(
            push.subscribe("bob", browser(1), "x"),
            Err(PushError::OtherPerson)
        ));
        assert!(push.is_subscribed("ada", &browser(1).endpoint));
        assert!(!push.is_subscribed("bob", &browser(1).endpoint));

        // One test per browser every TEST_EVERY.
        push.send_test("ada", &browser(1).endpoint).await.unwrap();
        assert!(matches!(
            push.send_test("ada", &browser(1).endpoint).await,
            Err(PushError::TooSoon)
        ));
        assert_eq!(fake.sent.lock().unwrap().len(), 1);
        std::fs::remove_dir_all(&d).ok();
    }

    /// A push service that never answers.
    struct Hang;
    impl Transport for Hang {
        fn send(
            &self,
            _: Outgoing,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u16, PushError>> + Send + '_>>
        {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hanging_push_service_is_given_up_at_the_deadline() {
        let d = dir("hang");
        let push = PushService::with_transport(&d, Arc::new(Hang)).unwrap();
        push.subscribe("ada", browser(1), "x").unwrap();
        push.subscribe("ada", browser(2), "x").unwrap();
        let started = tokio::time::Instant::now();
        let n = push
            .notify(&["ada".into()], &Notice::new("t", "b", "/attention", "k"))
            .await;
        assert_eq!(n, 0);
        assert_eq!(
            started.elapsed(),
            NOTIFY_DEADLINE,
            "both at once, then given up"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[tokio::test]
    async fn refused_subscriptions_and_gone_browsers() {
        let d = dir("refused");
        let fake = Arc::new(Fake::default());
        let push = PushService::with_transport(&d, fake.clone()).unwrap();
        let mut evil = browser(1);
        evil.endpoint = "https://192.168.1.1/admin".into();
        assert!(matches!(
            push.subscribe("ada", evil, "x"),
            Err(PushError::NotAllowed)
        ));
        let mut short = browser(1);
        short.keys.auth = URL_SAFE_NO_PAD.encode([1u8; 4]);
        assert!(push.subscribe("ada", short, "x").is_err());

        push.subscribe("ada", browser(1), "x").unwrap();
        assert!(matches!(
            push.send_test("bob", &browser(1).endpoint).await,
            Err(PushError::NotSubscribed)
        ));
        *fake.status.lock().unwrap() = 410;
        assert!(push.send_test("ada", &browser(1).endpoint).await.is_err());
        assert!(
            !push.is_subscribed("ada", &browser(1).endpoint),
            "a gone browser is forgotten"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn notices_are_short_plain_and_same_origin() {
        let ok = Notice::new("A\nB", "x".repeat(500), "/attention", "t")
            .checked()
            .unwrap();
        assert_eq!(ok.title, "A B");
        assert_eq!(ok.body.chars().count(), MAX_BODY);
        for url in [
            "https://example.com",
            "//evil.example",
            "attention",
            "/a b",
            "/\\x",
        ] {
            assert!(Notice::new("t", "b", url, "t").checked().is_err(), "{url}");
        }
        assert!(Notice::new(" ", "b", "/", "t").checked().is_err());
    }
}
