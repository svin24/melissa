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

/// Left out of a whole-device restore from backups that aren't encrypted (anyone who had the
/// drive could have changed them): the people, passwords and sessions, and the AI provider
/// settings. The device keeps its own, so the owner keeps their current sign-in. Each is
/// directly inside a [`BACKUP_STATE`] directory (checked by a test).
pub const PLAIN_LEFT_OUT: &[&str] = &[
    "/var/lib/melissa/auth",
    "/var/lib/melissa-container/etc-melissa/providers.toml",
];

/// The [`PLAIN_LEFT_OUT`] names directly in state directory `dir`.
pub fn plain_left_out(dir: &str) -> Vec<&'static str> {
    PLAIN_LEFT_OUT
        .iter()
        .filter_map(|p: &&'static str| {
            let p: &'static Path = Path::new(*p);
            (p.parent() == Some(Path::new(dir)))
                .then(|| p.file_name()?.to_str())
                .flatten()
        })
        .collect()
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
        // What an unencrypted restore leaves out sits directly in a state directory.
        let found: usize = BACKUP_STATE.iter().map(|d| plain_left_out(d).len()).sum();
        assert_eq!(found, PLAIN_LEFT_OUT.len());
        assert_eq!(plain_left_out("/var/lib/melissa"), ["auth"]);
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
