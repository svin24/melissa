use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex as StdMutex,
};

use super::*;

struct Fixture {
    auth: Auth,
    clock: Arc<AtomicU64>,
    events: Arc<StdMutex<Vec<AuthEvent>>>,
}

impl Fixture {
    fn new() -> Self {
        Self::with(Auth::in_memory())
    }

    fn with(auth: Auth) -> Self {
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let events = Arc::new(StdMutex::new(Vec::new()));
        let (c, e) = (clock.clone(), events.clone());
        let auth = auth
            .with_cost(Cost::Test)
            .with_clock(Arc::new(move || c.load(Ordering::SeqCst)))
            .with_events(Arc::new(move |ev: &AuthEvent| {
                e.lock().unwrap().push(ev.clone())
            }));
        Self {
            auth,
            clock,
            events,
        }
    }

    fn advance(&self, secs: u64) {
        self.clock.fetch_add(secs, Ordering::SeqCst);
    }

    fn actions(&self) -> Vec<&'static str> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.action)
            .collect()
    }

    fn claimed(&self) -> NewSession {
        let (code, _) = self.auth.setup_code().unwrap().unwrap();
        self.auth
            .claim(&code, "Ana", "owner-password", "198.51.100.1", "Firefox")
            .unwrap()
    }
}

#[test]
fn claim_needs_the_code_and_works_once() {
    let f = Fixture::new();
    assert!(!f.auth.has_owner());
    // No code asked for yet: nothing to claim with.
    assert_eq!(
        f.auth
            .claim("ABCDE-FGHJK", "ana", "owner-password", "a", "")
            .unwrap_err(),
        AuthError::SetupCodeExpired
    );
    let (code, expires) = f.auth.setup_code().unwrap().unwrap();
    assert_eq!(expires, 1_000_000 + SETUP_CODE_SECS);
    // The same code until it expires.
    assert_eq!(f.auth.setup_code().unwrap().unwrap().0, code);
    assert_eq!(
        f.auth
            .claim("WRONG-CODE2", "ana", "owner-password", "a", "")
            .unwrap_err(),
        AuthError::WrongSetupCode
    );
    // Case and dashes don't matter.
    let typed = code.to_lowercase().replace('-', " ");
    let s = f
        .auth
        .claim(&typed, "Ana", "owner-password", "a", "Firefox")
        .unwrap();
    assert_eq!(s.view.person.username, "ana");
    assert_eq!(s.view.person.role, Role::Owner);
    assert!(s.view.reauth_fresh);
    assert!(f.auth.has_owner());
    assert_eq!(f.auth.setup_code().unwrap(), None);
    assert_eq!(
        f.auth
            .claim(&code, "eve", "eve-password", "a", "")
            .unwrap_err(),
        AuthError::AlreadyClaimed
    );
    assert_eq!(f.actions(), vec!["auth.claim_failed", "auth.claim"]);
}

#[test]
fn setup_code_expires_and_burns_after_too_many_tries() {
    let f = Fixture::new();
    let (first, _) = f.auth.setup_code().unwrap().unwrap();
    f.advance(SETUP_CODE_SECS);
    assert_eq!(
        f.auth
            .claim(&first, "ana", "owner-password", "a", "")
            .unwrap_err(),
        AuthError::SetupCodeExpired
    );
    let (second, _) = f.auth.setup_code().unwrap().unwrap();
    assert_ne!(first, second);
    for i in 0..SETUP_CODE_TRIES {
        // Different sources, so only the code's own limit applies.
        let r = f
            .auth
            .claim("XXXXX-XXXXX", "ana", "owner-password", &format!("s{i}"), "");
        assert_eq!(r.unwrap_err(), AuthError::WrongSetupCode);
    }
    // Guessed at too often: even the right code no longer works.
    assert_eq!(
        f.auth
            .claim(&second, "ana", "owner-password", "z", "")
            .unwrap_err(),
        AuthError::SetupCodeExpired
    );
    assert_ne!(f.auth.setup_code().unwrap().unwrap().0, second);
}

#[test]
fn claim_from_one_address_slows_down() {
    let f = Fixture::new();
    f.auth.setup_code().unwrap();
    for _ in 0..SETUP_CODE_TRIES {
        let _ = f
            .auth
            .claim("XXXXX-XXXXX", "ana", "owner-password", "a", "");
    }
    // A new code (the old one is used up); the address still has its failures.
    f.auth.setup_code().unwrap();
    for _ in SETUP_CODE_TRIES..=limits::PER_SOURCE.free {
        let _ = f
            .auth
            .claim("XXXXX-XXXXX", "ana", "owner-password", "a", "");
    }
    assert!(matches!(
        f.auth
            .claim("XXXXX-XXXXX", "ana", "owner-password", "a", "")
            .unwrap_err(),
        AuthError::SlowDown { .. }
    ));
}

#[test]
fn login_checks_the_password_and_locks_out() {
    let f = Fixture::new();
    f.claimed();
    let s = f
        .auth
        .login("ANA ", "owner-password", "198.51.100.2", "Safari")
        .unwrap();
    assert_eq!(s.view.person.username, "ana");
    assert_eq!(
        f.auth
            .login("ana", "nope-nope", "198.51.100.2", "")
            .unwrap_err(),
        AuthError::WrongCredentials
    );
    // An unknown name gets the same answer.
    assert_eq!(
        f.auth
            .login("nobody", "nope-nope", "198.51.100.3", "")
            .unwrap_err(),
        AuthError::WrongCredentials
    );
    // Three free failures, then a wait, then a lockout at ten.
    for _ in 0..2 {
        f.auth.login("ana", "nope-nope", "a", "").unwrap_err();
    }
    assert!(f.auth.login("ana", "owner-password", "a", "").is_ok());
    for i in 0..limits::PER_USER.lock {
        f.advance(61);
        let e = f
            .auth
            .login("ana", "nope-nope", &format!("10.0.0.{i}"), "")
            .unwrap_err();
        assert_eq!(e, AuthError::WrongCredentials, "try {i}");
    }
    f.advance(61);
    // Locked: even the right password is refused for now.
    assert!(matches!(
        f.auth.login("ana", "owner-password", "b", ""),
        Err(AuthError::Locked { .. })
    ));
    f.advance(LOCKOUT_SECS);
    assert!(f.auth.login("ana", "owner-password", "b", "").is_ok());
    let actions = f.actions();
    assert!(actions.contains(&"auth.login"));
    assert!(actions.contains(&"auth.login_failed"));
    assert_eq!(actions.iter().filter(|a| **a == "auth.lockout").count(), 1);
}

#[test]
fn slow_down_refuses_without_checking() {
    let f = Fixture::new();
    f.claimed();
    for _ in 0..4 {
        let _ = f.auth.login("ana", "nope-nope", "a", "");
    }
    assert!(matches!(
        f.auth.login("ana", "owner-password", "a", ""),
        Err(AuthError::SlowDown { .. })
    ));
}

#[test]
fn sessions_expire_and_can_be_revoked() {
    let f = Fixture::new();
    let first = f.claimed();
    let owner = first.view.person.id.clone();
    let second = f.auth.login("ana", "owner-password", "a", "Phone").unwrap();
    assert_eq!(f.auth.sessions(&owner).len(), 2);
    let view = f.auth.session(&first.token).unwrap();
    assert_eq!(view.csrf, first.view.csrf);
    assert!(f.auth.session("forged").is_none());

    // Re-auth goes stale after five minutes.
    f.advance(REAUTH_SECS);
    assert!(!f.auth.session(&first.token).unwrap().reauth_fresh);
    assert_eq!(
        f.auth.reauth(&first.token, "wrong-one", "a").unwrap_err(),
        AuthError::WrongCredentials
    );
    f.auth.reauth(&first.token, "owner-password", "a").unwrap();
    assert!(f.auth.session(&first.token).unwrap().reauth_fresh);

    // Revoke one by id.
    assert!(f.auth.revoke_session(&owner, &second.view.id, "a"));
    assert!(f.auth.session(&second.token).is_none());
    assert!(!f.auth.revoke_session("someone-else", &first.view.id, "a"));

    // Idle timeout: used within the idle window it lives on, unused it ends.
    f.advance(SESSION_IDLE_SECS - 1);
    assert!(f.auth.session(&first.token).is_some());
    f.advance(SESSION_IDLE_SECS);
    assert!(f.auth.session(&first.token).is_none());

    // Absolute lifetime, however busy.
    let s = f.auth.login("ana", "owner-password", "a", "").unwrap();
    for _ in 0..(SESSION_MAX_SECS / (24 * 3600)) {
        f.advance(24 * 3600);
        f.auth.session(&s.token);
    }
    assert!(f.auth.session(&s.token).is_none());

    // Sign out everywhere.
    let a = f.auth.login("ana", "owner-password", "a", "").unwrap();
    let b = f.auth.login("ana", "owner-password", "a", "").unwrap();
    assert_eq!(f.auth.revoke_all(&owner, "a"), 2);
    assert!(f.auth.session(&a.token).is_none() && f.auth.session(&b.token).is_none());
    // Sign out.
    let c = f.auth.login("ana", "owner-password", "a", "").unwrap();
    f.auth.sign_out(&c.token, "a");
    assert!(f.auth.session(&c.token).is_none());
}

#[test]
fn invites_are_single_use_and_expire() {
    let f = Fixture::new();
    let owner = f.claimed().view.person;
    let inv = f.auth.create_invite(&owner.id, Role::Member, "a").unwrap();
    assert_eq!(f.auth.invites().len(), 1);
    assert!(f.auth.invite(&inv.token).is_some());
    assert!(f.auth.invite("forged").is_none());
    // Bad input keeps the invite usable.
    assert!(matches!(
        f.auth
            .accept_invite(&inv.token, "Bo b", "kid-password", "b", ""),
        Err(AuthError::UsernameInvalid(_))
    ));
    assert_eq!(
        f.auth
            .accept_invite(&inv.token, "ana", "kid-password", "b", "")
            .unwrap_err(),
        AuthError::UsernameTaken
    );
    let s = f
        .auth
        .accept_invite(&inv.token, "bob", "kid-password", "b", "Tablet")
        .unwrap();
    assert_eq!(s.view.person.role, Role::Member);
    assert_eq!(
        f.auth
            .accept_invite(&inv.token, "carl", "kid-password", "b", "")
            .unwrap_err(),
        AuthError::InviteInvalid
    );
    assert!(f.auth.invites().is_empty());

    // Expiry.
    let late = f.auth.create_invite(&owner.id, Role::Member, "a").unwrap();
    f.advance(INVITE_SECS);
    assert!(f.auth.invite(&late.token).is_none());
    assert_eq!(
        f.auth
            .accept_invite(&late.token, "carl", "kid-password", "b", "")
            .unwrap_err(),
        AuthError::InviteInvalid
    );
    // Revoked.
    let gone = f.auth.create_invite(&owner.id, Role::Member, "a").unwrap();
    assert!(f.auth.revoke_invite(&gone.info.id, &owner.id, "a"));
    assert!(f.auth.invite(&gone.token).is_none());
}

#[test]
fn reset_links_set_a_new_password_and_sign_out() {
    let f = Fixture::new();
    let owner = f.claimed().view.person;
    let inv = f.auth.create_invite(&owner.id, Role::Member, "a").unwrap();
    let bob = f
        .auth
        .accept_invite(&inv.token, "bob", "kid-password", "b", "")
        .unwrap();
    let reset = f
        .auth
        .reset_link(&owner.id, &bob.view.person.id, "a")
        .unwrap();
    assert_eq!(reset.info.username.as_deref(), Some("bob"));
    // A second link replaces the first.
    let reset2 = f
        .auth
        .reset_link(&owner.id, &bob.view.person.id, "a")
        .unwrap();
    assert!(f.auth.invite(&reset.token).is_none());
    let s = f
        .auth
        .accept_invite(&reset2.token, "ignored", "new-kid-password", "b", "")
        .unwrap();
    assert_eq!(s.view.person.username, "bob");
    assert!(f.auth.session(&bob.token).is_none(), "old sessions end");
    assert!(f.auth.login("bob", "kid-password", "c", "").is_err());
    assert!(f.auth.login("bob", "new-kid-password", "c", "").is_ok());

    // The host's owner reset.
    let o = f.auth.owner_reset().unwrap();
    assert_eq!(o.info.expires - o.info.created, OWNER_RESET_SECS);
    f.auth
        .accept_invite(&o.token, "", "new-owner-password", "h", "")
        .unwrap();
    assert!(f.auth.login("ana", "new-owner-password", "c", "").is_ok());
}

#[test]
fn members_can_be_removed_but_never_the_owner() {
    let f = Fixture::new();
    let owner = f.claimed().view.person;
    let inv = f.auth.create_invite(&owner.id, Role::Member, "a").unwrap();
    let bob = f
        .auth
        .accept_invite(&inv.token, "bob", "kid-password", "b", "")
        .unwrap();
    assert_eq!(
        f.auth.remove_member(&owner.id, &owner.id, "a").unwrap_err(),
        AuthError::OwnerProtected
    );
    let gone = f
        .auth
        .remove_member(&bob.view.person.id, &owner.id, "a")
        .unwrap();
    assert_eq!(gone.username, "bob");
    assert!(f.auth.session(&bob.token).is_none());
    assert_eq!(f.auth.people().len(), 1);
}

#[test]
fn change_password_signs_out_other_sessions() {
    let f = Fixture::new();
    let a = f.claimed();
    let b = f.auth.login("ana", "owner-password", "a", "").unwrap();
    assert_eq!(
        f.auth
            .change_password(&a.token, "wrong-pass", "brand-new-pass", "a")
            .unwrap_err(),
        AuthError::WrongCredentials
    );
    f.auth
        .change_password(&a.token, "owner-password", "brand-new-pass", "a")
        .unwrap();
    assert!(f.auth.session(&a.token).is_some());
    assert!(f.auth.session(&b.token).is_none());
}

#[test]
fn usernames_and_passwords_are_checked() {
    assert_eq!(check_username(" Ana.B ").unwrap(), "ana.b");
    assert!(check_username("").is_err());
    assert!(check_username("-ana").is_err());
    assert!(check_username("a b").is_err());
    assert!(check_username("host").is_err());
    assert!(check_username(&"a".repeat(33)).is_err());
    assert!(check_password("short", "ana").is_err());
    assert!(check_password("ana-is-long", "ana").is_ok());
    assert!(check_password("anaANAana", "anaanaana").is_err());
}

#[test]
fn the_file_is_private_and_keeps_only_hashes() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("melissa-auth-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let f = Fixture::with(Auth::open(&dir).unwrap());
    let s = f.claimed();
    let inv = f
        .auth
        .create_invite(&s.view.person.id, Role::Member, "a")
        .unwrap();
    let file = dir.join(FILE_NAME);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains(&s.token) && !text.contains(&inv.token));
    assert!(!text.contains("owner-password"));
    assert!(text.contains("$argon2id$"));
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    // Reopened: the session and the owner are still there.
    let again = Auth::open(&dir).unwrap().with_clock(Arc::new(|| 1_000_000));
    assert!(again.has_owner());
    assert!(again.session(&s.token).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn setup_code_survives_a_restart_until_used_or_expired() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("melissa-auth-setup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join(SETUP_FILE_NAME);
    let f = Fixture::with(Auth::open(&dir).unwrap());
    let (code, expires) = f.auth.setup_code().unwrap().unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    // A wrong try is counted on disk too.
    let _ = f
        .auth
        .claim("XXXXX-XXXXX", "ana", "owner-password", "a", "");

    // "Restart": the same code, the same expiry, the try remembered.
    let again = Fixture::with(Auth::open(&dir).unwrap());
    assert_eq!(
        again.auth.setup_code().unwrap().unwrap(),
        (code.clone(), expires)
    );
    assert_eq!(again.auth.lock().setup.as_ref().unwrap().failures, 1);

    // Expired: a restart doesn't bring it back; a new one replaces it on disk.
    let late = Fixture::with(Auth::open(&dir).unwrap());
    late.advance(SETUP_CODE_SECS);
    let (fresh, _) = late.auth.setup_code().unwrap().unwrap();
    assert_ne!(fresh, code);
    let reopened = Fixture::with(Auth::open(&dir).unwrap());
    reopened.advance(SETUP_CODE_SECS);
    assert_eq!(reopened.auth.setup_code().unwrap().unwrap().0, fresh);

    // Used: the file goes, and a restart has no code.
    reopened
        .auth
        .claim(&fresh, "ana", "owner-password", "a", "")
        .unwrap();
    assert!(!file.exists());
    let owned = Fixture::with(Auth::open(&dir).unwrap());
    assert_eq!(owned.auth.setup_code().unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// After a rollback: a login store a newer Melissa saved is read (signed-in people stay
/// signed in), never written (a new sign-in says why it cannot be saved), byte for byte.
#[test]
fn a_newer_melissas_login_store_is_read_and_never_written() {
    let dir = std::env::temp_dir().join(format!("melissa-auth-newer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let f = Fixture::with(Auth::open(&dir).unwrap());
    let s = f.claimed();
    let file = dir.join(FILE_NAME);
    let text = std::fs::read_to_string(&file).unwrap();
    let mut doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["format"], AUTH_FORMAT.current, "{text}");
    doc["format"] = 7.into();
    doc["passkeys"] = serde_json::json!([]);
    let newer = serde_json::to_string_pretty(&doc).unwrap();
    std::fs::write(&file, &newer).unwrap();

    let again = Fixture::with(Auth::open(&dir).unwrap());
    assert!(again.auth.has_owner());
    assert!(again.auth.session(&s.token).is_some());
    let err = again
        .auth
        .login("Ana", "owner-password", "198.51.100.1", "Firefox")
        .unwrap_err();
    assert!(
        matches!(&err, AuthError::Io(m) if m.contains("newer version of Melissa")),
        "{err:?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sign-out made while a newer Melissa's login store is read-only survives a restart (in
/// its own small file), and is folded into the store once that can be written again.
#[test]
fn sign_outs_last_while_a_newer_login_store_is_read_only() {
    let dir = std::env::temp_dir().join(format!("melissa-auth-revoked-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let f = Fixture::with(Auth::open(&dir).unwrap());
    let gone = f.claimed();
    let kept = f
        .auth
        .login("Ana", "owner-password", "198.51.100.1", "Firefox")
        .unwrap();
    let file = dir.join(FILE_NAME);
    let mut doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    doc["format"] = 7.into();
    let newer = serde_json::to_string_pretty(&doc).unwrap();
    std::fs::write(&file, &newer).unwrap();

    let older = Fixture::with(Auth::open(&dir).unwrap());
    older.auth.sign_out(&gone.token, "198.51.100.1");
    assert!(older.auth.session(&gone.token).is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);
    assert!(dir.join(REVOKED_FILE_NAME).exists());

    // Restarted, still on the older Melissa: the sign-out held.
    let restarted = Fixture::with(Auth::open(&dir).unwrap());
    assert!(restarted.auth.session(&gone.token).is_none());
    assert!(restarted.auth.session(&kept.token).is_some());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);

    // The store is writable again (here: back in this version's format): folded in.
    doc["format"] = AUTH_FORMAT.current.into();
    std::fs::write(&file, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    let updated = Fixture::with(Auth::open(&dir).unwrap());
    assert!(updated.auth.session(&gone.token).is_none());
    assert!(updated.auth.session(&kept.token).is_some());
    assert!(dir.join(REVOKED_FILE_NAME).exists());
    updated
        .auth
        .login("Ana", "owner-password", "198.51.100.1", "Firefox")
        .unwrap();
    assert!(!dir.join(REVOKED_FILE_NAME).exists());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains(&gone.view.id), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A login store from before formats existed (no `format` key) loads.
#[test]
fn a_login_store_from_before_formats_loads() {
    let dir = std::env::temp_dir().join(format!("melissa-auth-old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let f = Fixture::with(Auth::open(&dir).unwrap());
    let s = f.claimed();
    let file = dir.join(FILE_NAME);
    let text = std::fs::read_to_string(&file).unwrap();
    let mut doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    doc.as_object_mut().unwrap().remove("format");
    let old = serde_json::to_string_pretty(&doc).unwrap();
    assert!(!old.contains("format"));
    std::fs::write(&file, &old).unwrap();
    let again = Fixture::with(Auth::open(&dir).unwrap());
    assert!(again.auth.has_owner());
    assert!(again.auth.session(&s.token).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stale_setup_code_file_is_removed_once_claimed() {
    let dir = std::env::temp_dir().join(format!("melissa-auth-stale-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let f = Fixture::with(Auth::open(&dir).unwrap());
    f.claimed();
    // Left behind by a crash between the two writes.
    std::fs::write(
        dir.join(SETUP_FILE_NAME),
        br#"{"code":"ABCDE-FGHJK","expires":99999999999}"#,
    )
    .unwrap();
    let again = Auth::open(&dir).unwrap();
    assert!(!dir.join(SETUP_FILE_NAME).exists());
    assert_eq!(again.setup_code().unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

fn join(f: &Fixture, by: &str, role: Role, name: &str) -> NewSession {
    let inv = f.auth.create_invite(by, role, "a").unwrap();
    assert_eq!(inv.info.role, role);
    f.auth
        .accept_invite(&inv.token, name, "member-password", "b", "")
        .unwrap()
}

/// Owner, admins and members (2026-11-28): who may give which role, and the owner stays.
#[test]
fn roles_are_given_by_the_owner_and_admins_and_never_the_owners() {
    let f = Fixture::new();
    let owner = f.claimed().view.person;
    let robin = join(&f, &owner.id, Role::Admin, "robin");
    assert_eq!(robin.view.person.role, Role::Admin);
    let sam = join(&f, &robin.view.person.id, Role::Member, "sam");
    assert_eq!(sam.view.person.role, Role::Member);
    let (r, s) = (&robin.view.person.id, &sam.view.person.id);

    // An invite never makes an owner; a member gives nothing.
    assert_eq!(
        f.auth
            .create_invite(&owner.id, Role::Owner, "a")
            .unwrap_err(),
        AuthError::RoleInvalid
    );
    assert_eq!(
        f.auth.create_invite(s, Role::Member, "a").unwrap_err(),
        AuthError::NotAllowed
    );
    assert_eq!(
        f.auth.set_role(r, Role::Member, s, "a").unwrap_err(),
        AuthError::NotAllowed
    );
    assert_eq!(
        f.auth.reset_link(s, r, "a").unwrap_err(),
        AuthError::NotAllowed
    );
    assert_eq!(
        f.auth.remove_member(r, s, "a").unwrap_err(),
        AuthError::NotAllowed
    );

    // The owner's role and password are the owner's alone.
    assert_eq!(
        f.auth
            .set_role(&owner.id, Role::Member, r, "a")
            .unwrap_err(),
        AuthError::OwnerProtected
    );
    assert_eq!(
        f.auth.set_role(s, Role::Owner, &owner.id, "a").unwrap_err(),
        AuthError::RoleInvalid
    );
    assert_eq!(
        f.auth.reset_link(r, &owner.id, "a").unwrap_err(),
        AuthError::OwnerProtected
    );
    assert_eq!(
        f.auth.remove_member(&owner.id, r, "a").unwrap_err(),
        AuthError::OwnerProtected
    );
    assert!(f.auth.reset_link(&owner.id, &owner.id, "a").is_ok());

    // An admin makes a member an admin; the session sees it at once.
    f.auth.set_role(s, Role::Admin, r, "a").unwrap();
    assert_eq!(f.auth.session(&sam.token).unwrap().person.role, Role::Admin);
    assert!(f.actions().contains(&"auth.role_changed"));

    // An admin made a member loses the links they made.
    let pending = f.auth.create_invite(r, Role::Admin, "a").unwrap();
    f.auth.set_role(r, Role::Member, &owner.id, "a").unwrap();
    assert!(f.auth.invite(&pending.token).is_none());
    assert_eq!(f.auth.role_of(r), Some(Role::Member));
    assert_eq!(
        f.auth.session(&robin.token).unwrap().person.role,
        Role::Member
    );
}

/// What an image that reads up to format 1 sees of a format-2 store.
#[derive(Deserialize)]
struct OldData {
    accounts: Vec<OldAccount>,
}

#[derive(Deserialize)]
struct OldAccount {
    id: String,
    role: OldRole,
}

#[derive(Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum OldRole {
    Owner,
    Member,
}

const OLD_FORMAT: melissa_statefile::JsonFormat = melissa_statefile::Format {
    name: "login store",
    current: 1,
    migrations: &[],
    v1_marker: true,
};

/// Format 2: today's members stay members, the owner stays the owner; an older image reads
/// the store read-only and finds only the owner, so it never lets an admin or a member in with
/// the wider rights format 1 gave members.
#[test]
fn format_1_stores_migrate_and_older_images_see_only_the_owner() {
    let dir = std::env::temp_dir().join(format!("melissa-auth-roles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(FILE_NAME);
    let hash = password::hash("member-password", Cost::Test).unwrap();
    let v1 = serde_json::json!({
        "format": 1,
        "accounts": [
            {"id": "p-ana", "username": "ana", "role": "owner", "hash": hash, "created": 1},
            {"id": "p-bob", "username": "bob", "role": "member", "hash": hash, "created": 2},
        ],
        "invites": [],
        "sessions": [],
    });
    std::fs::write(&file, serde_json::to_string(&v1).unwrap()).unwrap();

    let f = Fixture::with(Auth::open(&dir).unwrap());
    assert_eq!(f.auth.role_of("p-ana"), Some(Role::Owner));
    assert_eq!(f.auth.role_of("p-bob"), Some(Role::Member));
    let bob = f.auth.login("bob", "member-password", "b", "").unwrap();
    let robin = join(&f, "p-ana", Role::Admin, "robin");
    let pending = f.auth.create_invite("p-ana", Role::Admin, "a").unwrap();

    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(doc["format"], 2);
    assert_eq!(doc["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(doc["people"].as_array().unwrap().len(), 2);

    // The older image: read-only, the owner only.
    let old = melissa_statefile::parse_json::<OldData>(
        &file,
        &OLD_FORMAT,
        &std::fs::read(&file).unwrap(),
    )
    .unwrap();
    assert!(old.read_only);
    let ids: Vec<(&str, &OldRole)> = old
        .value
        .accounts
        .iter()
        .map(|a| (a.id.as_str(), &a.role))
        .collect();
    assert_eq!(ids, [("p-ana", &OldRole::Owner)]);

    // Back on this version: everything is still there.
    let again = Fixture::with(Auth::open(&dir).unwrap());
    assert_eq!(
        again.auth.session(&bob.token).unwrap().person.role,
        Role::Member
    );
    assert_eq!(
        again.auth.session(&robin.token).unwrap().person.role,
        Role::Admin
    );
    assert_eq!(again.auth.invite(&pending.token).unwrap().role, Role::Admin);
    let _ = std::fs::remove_dir_all(&dir);
}
