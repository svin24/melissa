//! Who can open each app (2026-11-28, "Members and admins"): Everyone, Only one person, or
//! Chosen people, in `$XDG_CONFIG_HOME/melissa/app-people.json` (0600).
//!
//! It decides who sees an app in Melissa (the Apps list, menus, its address) and for whom
//! Melissa's agents act on it. The owner and admins always see and manage every app (the web
//! layer checks the role first). It does not block the app's own address on the network: the
//! app's own sign-in protects it there (PLAN Q120 (a)).
//!
//! An app without a setting is open to everyone (the apps from before this setting). A new
//! app starts as "Only" the person who asked for it ([`AppPeople::created`]); its setting goes
//! when it is removed ([`AppPeople::removed`]).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};

/// `app-people.json`'s format.
pub const FORMAT: melissa_statefile::JsonFormat = melissa_statefile::Format {
    name: "who can open each app",
    current: 1,
    migrations: &[],
    v1_marker: true,
};

pub const FILE_NAME: &str = "app-people.json";

/// Who may open one app (besides the owner and admins).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "open", rename_all = "snake_case")]
pub enum WhoOpens {
    Everyone,
    /// One person (account id): who asked for it, or who chose "Only me".
    Only {
        person: String,
    },
    /// These people (account ids).
    Chosen {
        people: Vec<String>,
    },
}

impl WhoOpens {
    /// `person` may open it (the role is the caller's to check first).
    pub fn lets(&self, person: &str) -> bool {
        match self {
            Self::Everyone => true,
            Self::Only { person: p } => p == person,
            Self::Chosen { people } => people.iter().any(|p| p == person),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    apps: BTreeMap<String, WhoOpens>,
}

struct Inner {
    path: Option<PathBuf>,
    file: Mutex<File>,
    /// A newer Melissa's file: read as well as this version can, never written; until then
    /// every app with a setting this version could not read counts as Only (nobody but the
    /// owner and admins).
    read_only: bool,
}

/// The store. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct AppPeople {
    inner: Arc<Inner>,
}

#[derive(Debug, thiserror::Error)]
pub enum AppPeopleError {
    #[error("{0}")]
    Save(String),
}

impl AppPeople {
    /// Open `path`. A file that can't be read, or a newer Melissa's, fails closed: no app has a
    /// setting this version can use, and every app counts as the owner's and admins' only
    /// until it is fixed (or Melissa is updated again). A newer format is never read leniently:
    /// whatever it adds could narrow who may open an app.
    pub fn open(path: &Path) -> Self {
        let (file, read_only, broken) = match melissa_statefile::read_json::<File>(path, &FORMAT) {
            Ok(Some(l)) => (l.value, l.read_only, false),
            Ok(None) => (File::default(), false, false),
            Err(e) => {
                tracing::error!("{e}; members see no app until it is fixed");
                (File::default(), true, true)
            }
        };
        Self {
            inner: Arc::new(Inner {
                path: Some(path.to_path_buf()),
                file: Mutex::new(file),
                read_only: read_only || broken,
            }),
        }
        .closed_if(broken || read_only)
    }

    /// No file (tests, routers without settings).
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Inner {
                path: None,
                file: Mutex::new(File::default()),
                read_only: false,
            }),
        }
    }

    fn closed_if(self, broken: bool) -> Self {
        if broken {
            lock(&self.inner.file)
                .apps
                .insert(BROKEN.into(), WhoOpens::Everyone);
        }
        self
    }

    /// Who may open `app` (Everyone when it has no setting).
    pub fn get(&self, app: &str) -> WhoOpens {
        let file = lock(&self.inner.file);
        if file.apps.contains_key(BROKEN) {
            return WhoOpens::Chosen { people: Vec::new() };
        }
        file.apps.get(app).cloned().unwrap_or(WhoOpens::Everyone)
    }

    /// May `person` (a member) open `app`?
    pub fn lets(&self, person: &str, app: &str) -> bool {
        self.get(app).lets(person)
    }

    /// Set who may open `app`.
    pub fn set(&self, app: &str, who: WhoOpens) -> Result<(), AppPeopleError> {
        self.change(|f| {
            f.apps.insert(app.to_string(), who);
        })
    }

    /// A new app was installed for `person`: Only them. Nobody asked (None): Everyone (no
    /// setting). Either way a setting an earlier app of the same name left behind is replaced:
    /// it was about another app.
    pub fn created(&self, app: &str, person: Option<&str>) -> Result<(), AppPeopleError> {
        match person {
            Some(person) => self.set(
                app,
                WhoOpens::Only {
                    person: person.to_string(),
                },
            ),
            None => self.removed(app),
        }
    }

    /// `app` was removed: its setting goes with it (Everyone again, should an app of that
    /// name come back without anyone asking for it).
    pub fn removed(&self, app: &str) -> Result<(), AppPeopleError> {
        if !lock(&self.inner.file).apps.contains_key(app) {
            return Ok(());
        }
        self.change(|f| {
            f.apps.remove(app);
        })
    }

    /// `person` was removed: they leave every Chosen list, and what was Only theirs becomes
    /// Only `to`'s (the owner's).
    pub fn forget(&self, person: &str, to: &str) -> Result<(), AppPeopleError> {
        self.change(|f| {
            for who in f.apps.values_mut() {
                match who {
                    WhoOpens::Only { person: p } if p == person => *p = to.to_string(),
                    WhoOpens::Chosen { people } => people.retain(|p| p != person),
                    _ => {}
                }
            }
        })
    }

    fn change(&self, f: impl FnOnce(&mut File)) -> Result<(), AppPeopleError> {
        if self.inner.read_only {
            return Err(AppPeopleError::Save(
                "this setting was saved by a newer Melissa (or can't be read) and is left as \
                 it is"
                    .into(),
            ));
        }
        let mut file = lock(&self.inner.file);
        let mut next = file.clone();
        f(&mut next);
        if let Some(path) = &self.inner.path {
            melissa_statefile::save_json(path, &FORMAT, &next, true)
                .map_err(|e| AppPeopleError::Save(e.to_string()))?;
        }
        *file = next;
        Ok(())
    }
}

/// Marks a store whose file could not be read (never a valid app name).
const BROKEN: &str = "-broken-";

fn lock(m: &Mutex<File>) -> std::sync::MutexGuard<'_, File> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_start_open_new_ones_only_for_who_asked_and_settings_last() {
        let dir = crate::test_support::scratch("app-people");
        let path = dir.join(FILE_NAME);
        let s = AppPeople::open(&path);
        assert_eq!(s.get("nextcloud"), WhoOpens::Everyone);
        assert!(s.lets("p-sam", "nextcloud"));
        // A stale setting (an earlier "minecraft", for kim) is replaced by the new app's.
        s.created("minecraft", Some("p-kim")).unwrap();
        s.created("minecraft", Some("p-sam")).unwrap();
        assert!(s.lets("p-sam", "minecraft") && !s.lets("p-kim", "minecraft"));
        s.created("nobodys", Some("p-kim")).unwrap();
        s.created("nobodys", None).unwrap();
        assert_eq!(s.get("nobodys"), WhoOpens::Everyone);
        // Removed: the setting goes with the app.
        s.set("gone", WhoOpens::Chosen { people: vec![] }).unwrap();
        s.removed("gone").unwrap();
        assert_eq!(s.get("gone"), WhoOpens::Everyone);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("\"gone\""));
        s.set(
            "photos",
            WhoOpens::Chosen {
                people: vec!["p-sam".into(), "p-kim".into()],
            },
        )
        .unwrap();
        let again = AppPeople::open(&path);
        assert!(again.lets("p-kim", "photos") && !again.lets("p-kim", "minecraft"));
        again.forget("p-sam", "p-owner").unwrap();
        assert_eq!(
            again.get("minecraft"),
            WhoOpens::Only {
                person: "p-owner".into()
            }
        );
        assert!(!again.lets("p-sam", "photos") && again.lets("p-kim", "photos"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A broken or newer file never opens apps to members.
    #[test]
    fn a_file_that_cant_be_read_fails_closed() {
        let dir = crate::test_support::scratch("app-people-broken");
        let path = dir.join(FILE_NAME);
        std::fs::write(&path, "{not json").unwrap();
        let s = AppPeople::open(&path);
        assert!(!s.lets("p-sam", "nextcloud"));
        assert!(s.set("nextcloud", WhoOpens::Everyone).is_err());
        std::fs::write(
            &path,
            r#"{"format": 9, "apps": {"x": {"open": "groups", "groups": ["kids"]}}}"#,
        )
        .unwrap();
        let s = AppPeople::open(&path);
        assert!(!s.lets("p-sam", "x"));
        // Newer, though this version could parse it: still closed, not read leniently.
        std::fs::write(&path, r#"{"format": 9, "apps": {}}"#).unwrap();
        let s = AppPeople::open(&path);
        assert!(!s.lets("p-sam", "nextcloud"));
        assert!(s.set("nextcloud", WhoOpens::Everyone).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
