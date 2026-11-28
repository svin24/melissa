//! What a backup of Melissa's own state holds. The lists live with the factory reset's
//! (`melissa_settings::factory_reset`: [`BACKUP_STATE`], [`BACKUP_EXCLUDE`],
//! [`BACKUP_ELSEWHERE`]), so a state file is either erased and backed up, or neither; this
//! module turns them into paths under a root.

use std::path::{Path, PathBuf};

pub use melissa_settings::factory_reset::{BACKUP_ELSEWHERE, BACKUP_EXCLUDE, BACKUP_STATE};

use crate::at;

/// The state directories that exist under `root`.
pub fn state_paths(root: &Path) -> Vec<PathBuf> {
    BACKUP_STATE
        .iter()
        .map(|p| at(root, p))
        .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .collect()
}

/// The excludes under `root` (restic patterns: absolute paths without glob characters).
pub fn state_excludes(root: &Path) -> Vec<PathBuf> {
    BACKUP_EXCLUDE.iter().map(|p| at(root, p)).collect()
}

/// ALL that a whole-device restore takes from backups that aren't encrypted (owner decision
/// 2026-11-28, PLAN Q113 (e)): anyone who had the drive could have changed them, so only the
/// chats and the files come back (app data comes back per app, through the re-install the
/// owner confirms). Everything else starts fresh, that is, stays as it is on this device:
/// sign-ins and providers, agent permissions, schedules, agent settings and the registry's
/// grants, the agent users, device settings (`server.toml`, `ui.toml`, `tailscale.toml`,
/// `app-access.toml`, the cluster setting), the audit log. Nothing from the drive may give an
/// agent new powers. An allowlist, so a state file added later starts fresh until it is
/// listed here. A `*` component is any one name.
pub const PLAIN_RESTORED: &[&str] = &[
    "/var/lib/melissa/lead/transcript.jsonl",
    "/var/lib/melissa/lead/transcript.jsonl.1",
    "/var/lib/melissa/lead/chats",
    "/var/lib/melissa/agents/*/transcript.jsonl",
    "/var/lib/melissa/agents/*/transcript.jsonl.1",
    "/var/lib/melissa/agents/*/chats",
    "/var/lib/melissa/threads",
    "/var/lib/melissa/files/boxes",
    "/var/lib/melissa/files/index",
];

/// The conversation directories whose chats [`PLAIN_RESTORED`] brings back: each is marked
/// tainted after such a restore (the agent treats the chat as untrusted content).
pub const PLAIN_CONVERSATIONS: &[&str] = &["/var/lib/melissa/lead", "/var/lib/melissa/agents/*"];

/// The [`PLAIN_RESTORED`] patterns inside state directory `dir`, as components.
fn plain_patterns(dir: &str) -> Vec<Vec<&'static str>> {
    patterns_in(PLAIN_RESTORED, dir)
}

fn patterns_in(list: &'static [&'static str], dir: &str) -> Vec<Vec<&'static str>> {
    list.iter()
        .filter_map(|p| {
            let rest = p.strip_prefix(dir)?.strip_prefix('/')?;
            Some(rest.split('/').collect())
        })
        .collect()
}

fn component_matches(pattern: &str, name: &str) -> bool {
    pattern == "*" || pattern == name
}

/// Where `rel` (components below the state directory) stands against `patterns`.
#[derive(Debug, PartialEq, Eq)]
enum Fit {
    /// A listed path (or inside one): taken from the backup.
    Listed,
    /// A directory on the way to a listed path: looked into.
    Above,
    /// Neither: starts fresh.
    Other,
}

fn fit(patterns: &[Vec<&str>], rel: &[String]) -> Fit {
    let mut above = false;
    for p in patterns {
        let n = p.len().min(rel.len());
        if !p[..n]
            .iter()
            .zip(&rel[..n])
            .all(|(p, r)| component_matches(p, r))
        {
            continue;
        }
        if rel.len() >= p.len() {
            return Fit::Listed;
        }
        above = true;
    }
    if above {
        Fit::Above
    } else {
        Fit::Other
    }
}

/// Does an unencrypted restore take anything from state directory `dir`?
pub fn plain_restores_any(dir: &str) -> bool {
    !plain_patterns(dir).is_empty()
}

/// What [`walk`] calls for each entry: its path, its components below the root, its fit.
type Found<'a> = dyn FnMut(&Path, &[String], Fit) -> std::io::Result<()> + 'a;

/// Walk `root` (never following a symlink), calling `found` with each entry's components below
/// `root` and whether it is listed or other; directories above a listed path are looked into.
fn walk(
    root: &Path,
    patterns: &[Vec<&str>],
    rel: &mut Vec<String>,
    found: &mut Found<'_>,
) -> std::io::Result<()> {
    let here = rel.iter().fold(root.to_path_buf(), |p, c| p.join(c));
    for e in std::fs::read_dir(&here)? {
        let e = e?;
        let Some(name) = e.file_name().to_str().map(str::to_string) else {
            // Melissa never writes such a name: refused rather than guessed at.
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is not a UTF-8 name", e.path().display()),
            ));
        };
        rel.push(name);
        let f = fit(patterns, rel);
        let is_dir = e.file_type()?.is_dir();
        match f {
            Fit::Above if is_dir => walk(root, patterns, rel, found)?,
            Fit::Above => found(&e.path(), rel, Fit::Other)?,
            f => found(&e.path(), rel, f)?,
        }
        rel.pop();
    }
    Ok(())
}

/// Reduce a restored copy of state directory `dir` (at `staged`) to what an unencrypted
/// restore takes ([`PLAIN_RESTORED`]); everything else in it is removed.
pub fn plain_prune(dir: &str, staged: &Path) -> std::io::Result<()> {
    let patterns = plain_patterns(dir);
    walk(staged, &patterns, &mut Vec::new(), &mut |path, _, f| {
        if f == Fit::Other {
            let m = path.symlink_metadata()?;
            if m.is_dir() {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    })
}

/// For an unencrypted restore of state directory `dir`: the paths below the live copy `live`
/// that stay as they are (everything not in [`PLAIN_RESTORED`]), relative, `/`-separated.
/// The swap moves them over into the restored copy.
pub fn plain_kept(dir: &str, live: &Path) -> std::io::Result<Vec<String>> {
    let patterns = plain_patterns(dir);
    let mut kept = Vec::new();
    match walk(live, &patterns, &mut Vec::new(), &mut |_, rel, f| {
        if f == Fit::Other {
            kept.push(rel.join("/"));
        }
        Ok(())
    }) {
        Ok(()) => Ok(kept),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The conversation directories in a restored copy of state directory `dir` (at `staged`)
/// that hold restored chats ([`PLAIN_CONVERSATIONS`]).
pub fn plain_conversations(dir: &str, staged: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in patterns_in(PLAIN_CONVERSATIONS, dir) {
        let mut found = vec![staged.to_path_buf()];
        for c in p {
            let mut next = Vec::new();
            for base in found {
                if c == "*" {
                    let Ok(entries) = std::fs::read_dir(&base) else {
                        continue;
                    };
                    for e in entries {
                        let e = e?;
                        if e.file_type()?.is_dir() {
                            next.push(e.path());
                        }
                    }
                } else if base.join(c).is_dir() {
                    next.push(base.join(c));
                }
            }
            found = next;
        }
        out.extend(found);
    }
    Ok(out)
}

/// For a restore of state directory `dir` (one of [`BACKUP_STATE`]): the names directly in it
/// that stay as they are on this device (excluded from backups, so a backup has none).
pub fn kept_names(dir: &str) -> Vec<&'static str> {
    BACKUP_EXCLUDE
        .iter()
        .filter_map(|e: &&'static str| {
            let e: &'static Path = Path::new(*e);
            // Only direct children: a deeper exclude would live inside a restored child and
            // simply be missing after a restore.
            (e.parent() == Some(Path::new(dir)))
                .then(|| e.file_name()?.to_str())
                .flatten()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch;

    #[test]
    fn state_is_the_reset_list_minus_excludes() {
        assert!(BACKUP_STATE.contains(&"/var/lib/melissa"));
        // Everything an unencrypted restore takes is inside a state directory.
        for p in PLAIN_RESTORED.iter().chain(PLAIN_CONVERSATIONS) {
            assert!(
                BACKUP_STATE.iter().any(|d| p.starts_with(&format!("{d}/"))),
                "{p}"
            );
        }
        assert!(plain_restores_any("/var/lib/melissa"));
        assert!(!plain_restores_any(
            "/var/lib/melissa-container/etc-melissa"
        ));
        for e in [
            "/var/lib/melissa/tmp",
            "/var/lib/melissa/models",
            "/var/lib/melissa-container/etc-melissa/cluster-join.token",
        ] {
            assert!(BACKUP_EXCLUDE.contains(&e), "{e}");
        }
        // Tailscale's node key and k3s are never part of the state item.
        for p in ["/var/lib/melissa-tailscale", "/var/lib/rancher/k3s"] {
            assert!(BACKUP_ELSEWHERE.contains(&p));
            assert!(!BACKUP_STATE.iter().any(|s| Path::new(p).starts_with(s)));
        }
    }

    /// A state tree with what Melissa keeps: chats and files, and everything that starts
    /// fresh after an unencrypted restore.
    fn state_tree(root: &Path, mark: &str) {
        for f in [
            "lead/transcript.jsonl",
            "lead/transcript.jsonl.1",
            "lead/chats/old.jsonl",
            "lead/backend.json",
            "lead/session.json",
            "lead/agent-sessions/codex/x",
            "agents/d-1.a2/transcript.jsonl",
            "agents/d-1.a2/chats/old.jsonl",
            "agents/d-1.a2/session.json",
            "agents/registry.json",
            "threads/a__b.jsonl",
            "files/boxes/box1/notes.txt",
            "files/index/box1.json",
            "files/retention.json",
            "permissions.json",
            "schedules.json",
            "agent-users.json",
            "auth/auth.json",
            "device.json",
            "audit.jsonl",
            "work/lead/CLAUDE.md",
            "app-secret-prints/notes.json",
            "push/subscriptions.json",
        ] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, mark).unwrap();
        }
    }

    fn files_below(root: &Path) -> Vec<String> {
        fn go(root: &Path, here: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(here).unwrap().flatten() {
                if e.file_type().unwrap().is_dir() {
                    go(root, &e.path(), out);
                } else {
                    let rel = e.path().strip_prefix(root).unwrap().to_path_buf();
                    out.push(rel.to_string_lossy().into_owned());
                }
            }
        }
        let mut out = Vec::new();
        go(root, root, &mut out);
        out.sort();
        out
    }

    /// Owner decision 2026-11-28 (PLAN Q113 (e)): from an unencrypted backup only the chats
    /// and files; nothing that could give an agent new powers.
    #[test]
    fn an_unencrypted_restore_takes_only_chats_and_files() {
        let dir = "/var/lib/melissa";
        let staged = scratch("plain-prune");
        state_tree(&staged, "backup");
        plain_prune(dir, &staged).unwrap();
        assert_eq!(
            files_below(&staged),
            [
                "agents/d-1.a2/chats/old.jsonl",
                "agents/d-1.a2/transcript.jsonl",
                "files/boxes/box1/notes.txt",
                "files/index/box1.json",
                "lead/chats/old.jsonl",
                "lead/transcript.jsonl",
                "lead/transcript.jsonl.1",
                "threads/a__b.jsonl",
            ]
        );
        // The conversations whose chats came back.
        let mut convs = plain_conversations(dir, &staged).unwrap();
        convs.sort();
        assert_eq!(convs, [staged.join("agents/d-1.a2"), staged.join("lead")]);

        // The live side: everything else stays.
        let live = scratch("plain-kept");
        state_tree(&live, "device");
        let mut kept = plain_kept(dir, &live).unwrap();
        kept.sort();
        for k in [
            "lead/backend.json",
            "lead/session.json",
            "lead/agent-sessions",
            "agents/d-1.a2/session.json",
            "agents/registry.json",
            "files/retention.json",
            "permissions.json",
            "schedules.json",
            "agent-users.json",
            "auth",
            "device.json",
            "audit.jsonl",
            "work",
            "app-secret-prints",
            "push",
        ] {
            assert!(kept.contains(&k.to_string()), "{k}: {kept:?}");
        }
        for k in &kept {
            assert_ne!(
                fit(&plain_patterns(dir), std::slice::from_ref(k)),
                Fit::Listed,
                "{k}"
            );
            assert!(!k.contains("transcript") && !k.starts_with("files/boxes"));
        }
        assert!(plain_kept(dir, &live.join("missing")).unwrap().is_empty());
        // A listed name that is a file where a directory belongs is not looked into.
        let odd = scratch("plain-odd");
        std::fs::write(odd.join("agents"), "x").unwrap();
        plain_prune(dir, &odd).unwrap();
        assert!(files_below(&odd).is_empty());
    }

    #[test]
    fn paths_are_rooted_and_only_existing_ones_count() {
        let root = scratch("inventory");
        assert!(state_paths(&root).is_empty());
        std::fs::create_dir_all(root.join("var/lib/melissa")).unwrap();
        assert_eq!(state_paths(&root), vec![root.join("var/lib/melissa")]);
        assert!(state_excludes(&root).contains(&root.join("var/lib/melissa/tmp")));
    }

    #[test]
    fn kept_names_are_the_direct_excludes() {
        let kept = kept_names("/var/lib/melissa");
        // The provider sign-ins (the home) are never backed up: this device's stay.
        assert!(
            kept.contains(&"tmp") && kept.contains(&"models") && kept.contains(&"home"),
            "{kept:?}"
        );
        assert!(!kept.contains(&"auth"), "{kept:?}");
        let etc = kept_names("/var/lib/melissa-container/etc-melissa");
        assert!(etc.contains(&"server.toml"), "{etc:?}");
    }
}
