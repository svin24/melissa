//! Small file helpers: atomic writes, bounded reads that never follow a symlink, tree copies
//! and the swap that puts a restored directory in place.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use crate::{io, BackupError};

fn nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

/// Opening a FIFO for reading blocks until a writer comes; this makes it return at once (the
/// file type is checked right after).
fn nonblock() -> i32 {
    rustix::fs::OFlags::NONBLOCK.bits() as i32
}

/// How long a restore's safety copy of the replaced data is kept (owner decision 2026-11-28).
pub const PRE_RESTORE_DAYS: i64 = 7;
const PRE_RESTORE: &str = ".pre-restore-";
/// `20261128T031000Z`: a safety copy's time, in its name.
const STAMP: &str = "%Y%m%dT%H%M%SZ";

/// Write `data` to `path` atomically: a new temporary file with `mode` (never through a
/// symlink), fsync, rename, fsync the directory. `group_of_dir`: the file gets its directory's
/// group (status files the server reads).
pub(crate) fn write_atomic(
    path: &Path,
    data: &[u8],
    mode: u32,
    group_of_dir: bool,
) -> Result<(), BackupError> {
    let dir = path
        .parent()
        .ok_or_else(|| BackupError::Failed(format!("{} has no directory", path.display())))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let write = || -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(nofollow())
            .open(&tmp)?;
        // The umask may have narrowed it.
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        if group_of_dir {
            let gid = dir.metadata()?.gid();
            std::os::unix::fs::fchown(&f, None, Some(gid))?;
        }
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        File::open(dir)?.sync_all()
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(format!("writing {}", path.display()))(e)
    })
}

/// Read at most `max` bytes of text from `path`; `None` when it doesn't exist. A symlink, a
/// FIFO, a device or anything else that is not a regular file, or a bigger file, is an error
/// (and never blocks).
pub(crate) fn read_small(path: &Path, max: u64) -> Result<Option<String>, BackupError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nofollow() | nonblock())
        .open(path);
    let file = match file {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(format!("reading {}", path.display()))(e)),
    };
    let meta = file
        .metadata()
        .map_err(io(format!("reading {}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(BackupError::Invalid(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let mut text = String::new();
    file.take(max + 1)
        .read_to_string(&mut text)
        .map_err(io(format!("reading {}", path.display())))?;
    if text.len() as u64 > max {
        return Err(BackupError::Invalid(format!(
            "{} is larger than {max} bytes",
            path.display()
        )));
    }
    Ok(Some(text))
}

/// Make `dir` (and its parents) with `mode` on the last part.
pub(crate) fn ensure_dir(dir: &Path, mode: u32) -> Result<(), BackupError> {
    std::fs::create_dir_all(dir).map_err(io(format!("creating {}", dir.display())))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
        .map_err(io(format!("setting the mode of {}", dir.display())))
}

/// Remove `path` (a directory tree or a file) if it is there; never follows a symlink.
pub(crate) fn remove_any(path: &Path) -> Result<(), BackupError> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(format!("reading {}", path.display()))(e)),
        Ok(m) if m.is_dir() => {
            std::fs::remove_dir_all(path).map_err(io(format!("removing {}", path.display())))
        }
        Ok(_) => std::fs::remove_file(path).map_err(io(format!("removing {}", path.display()))),
    }
}

/// A fresh, empty staging directory (root only).
pub(crate) fn fresh_dir(dir: &Path) -> Result<(), BackupError> {
    remove_any(dir)?;
    ensure_dir(dir, 0o700)
}

/// Copy `src` to `dst` (a file, a symlink as a symlink, or a directory tree), keeping modes.
/// `dst` must not exist.
pub(crate) fn copy_tree(src: &Path, dst: &Path) -> Result<(), BackupError> {
    let meta = src
        .symlink_metadata()
        .map_err(io(format!("reading {}", src.display())))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(src).map_err(io(format!("reading {}", src.display())))?;
        std::os::unix::fs::symlink(&target, dst).map_err(io(format!("linking {}", dst.display())))
    } else if ft.is_dir() {
        std::fs::create_dir(dst).map_err(io(format!("creating {}", dst.display())))?;
        let entries = std::fs::read_dir(src).map_err(io(format!("reading {}", src.display())))?;
        for e in entries {
            let e = e.map_err(io(format!("reading {}", src.display())))?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
        std::fs::set_permissions(dst, meta.permissions())
            .map_err(io(format!("setting the mode of {}", dst.display())))
    } else if ft.is_file() {
        std::fs::copy(src, dst).map_err(io(format!("copying {}", src.display())))?;
        std::fs::set_permissions(dst, meta.permissions())
            .map_err(io(format!("setting the mode of {}", dst.display())))
    } else {
        // Sockets, fifos and devices are not data.
        Ok(())
    }
}

/// The UTC stamp for a safety copy made at `unix` seconds.
pub fn stamp(unix: i64) -> String {
    jiff::Timestamp::from_second(unix)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .strftime(STAMP)
        .to_string()
}

/// `<dst>.pre-restore-<stamp>`: where the data a restore replaced is kept for
/// [`PRE_RESTORE_DAYS`]. Never an existing path: a second restore in the same second gets
/// `-2`, `-3`, ...
pub fn pre_restore_path(dst: &Path, stamp: &str) -> PathBuf {
    let base = {
        let mut s = dst.as_os_str().to_owned();
        s.push(PRE_RESTORE);
        s.push(stamp);
        s
    };
    let mut candidate = PathBuf::from(&base);
    let mut n = 2;
    while candidate.symlink_metadata().is_ok() {
        let mut s = base.clone();
        s.push(format!("-{n}"));
        candidate = PathBuf::from(s);
        n += 1;
    }
    candidate
}

/// When the safety copy `name` was made (from its name), if it is one.
fn pre_restore_time(name: &str) -> Option<i64> {
    let (_, rest) = name.rsplit_once(PRE_RESTORE)?;
    let stamp = rest.get(..16)?;
    let civil = jiff::civil::DateTime::strptime("%Y%m%dT%H%M%S", stamp.strip_suffix('Z')?).ok()?;
    civil
        .to_zoned(jiff::tz::TimeZone::UTC)
        .ok()
        .map(|z| z.timestamp().as_second())
}

/// Remove the safety copies directly in `dir` older than [`PRE_RESTORE_DAYS`] at `now`.
/// Returns what went; a missing `dir` is nothing to do.
pub(crate) fn prune_pre_restore(dir: &Path, now: i64) -> Result<Vec<PathBuf>, BackupError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(format!("reading {}", dir.display()))(e)),
    };
    let mut removed = Vec::new();
    for e in entries {
        let e = e.map_err(io(format!("reading {}", dir.display())))?;
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(made) = pre_restore_time(&name) else {
            continue;
        };
        if now - made > PRE_RESTORE_DAYS * 86_400 {
            remove_any(&e.path())?;
            removed.push(e.path());
        }
    }
    Ok(removed)
}

/// `path` exists, is not a symlink, and resolves to a place inside `base` (no symlink on the
/// way leads out). For anything read from a restored snapshot before it is used.
pub(crate) fn inside(base: &Path, path: &Path) -> Result<(), BackupError> {
    let refuse = |why: &str| {
        Err(BackupError::Invalid(format!(
            "{} in the backup {why}; not using it",
            path.display()
        )))
    };
    match path.symlink_metadata() {
        Ok(m) if m.file_type().is_symlink() => return refuse("is a symlink"),
        Ok(_) => {}
        Err(e) => return Err(io(format!("reading {}", path.display()))(e)),
    }
    let base = base
        .canonicalize()
        .map_err(io(format!("reading {}", base.display())))?;
    let real = path
        .canonicalize()
        .map_err(io(format!("reading {}", path.display())))?;
    if real.starts_with(&base) && real != base {
        Ok(())
    } else {
        refuse("leads outside the restored copy")
    }
}

/// Is `path` a mount point (another file system than its parent's)? A drive that isn't
/// mounted leaves an empty directory on the parent's file system (e.g. tmpfs `/run`).
pub(crate) fn is_mount_point(path: &Path) -> Result<bool, BackupError> {
    let meta = path
        .symlink_metadata()
        .map_err(io(format!("reading {}", path.display())))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(false);
    }
    let parent = path.join("..");
    let up = parent
        .metadata()
        .map_err(io(format!("reading {}", parent.display())))?;
    Ok(meta.dev() != up.dev())
}

/// Put the restored `src` in place of `dst`, keeping what was there as a safety copy
/// ([`pre_restore_path`] with `stamp`; never removing an older one). Returns the safety copy,
/// when there was something to keep. `keep`: paths inside `dst` (names, or `a/b` relative
/// paths) that stay as they are
/// on this device (moved over into the restored copy first, when it has none). Both on one
/// file system: a rename, never a copy.
pub(crate) fn swap_in(
    src: &Path,
    dst: &Path,
    keep: &[&str],
    stamp: &str,
) -> Result<Option<PathBuf>, BackupError> {
    swap_in_tracked(src, dst, keep, stamp).map(|s| s.pre)
}

/// What [`swap_in_tracked`] did, so [`swap_back`] can undo it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Swapped {
    /// The safety copy of what was in place (`None`: nothing was).
    pub pre: Option<PathBuf>,
    /// The kept names moved from the live directory into the restored one.
    pub moved: Vec<String>,
}

/// [`swap_in`], returning what moved. On failure everything is as it was: the live data back
/// in place, with the kept names moved back into it.
pub(crate) fn swap_in_tracked(
    src: &Path,
    dst: &Path,
    keep: &[&str],
    stamp: &str,
) -> Result<Swapped, BackupError> {
    let dst_meta = dst.symlink_metadata();
    let mut moved: Vec<String> = Vec::new();
    // The kept names back where they came from (the live directory is in place again).
    let put_back = |moved: &[String]| {
        for k in moved {
            let (from, to) = (src.join(k), dst.join(k));
            if to.symlink_metadata().is_err() {
                if let Err(e) = std::fs::rename(&from, &to) {
                    tracing::warn!("backup: moving {} back: {e}", from.display());
                }
            }
        }
    };
    let mut kept_copy = None;
    if let Ok(m) = &dst_meta {
        if m.file_type().is_symlink() {
            return Err(BackupError::Invalid(format!(
                "{} is a symlink; not replacing it",
                dst.display()
            )));
        }
        if m.is_dir() && src.is_dir() {
            for k in keep {
                let (from, to) = (dst.join(k), src.join(k));
                if from.symlink_metadata().is_ok() && to.symlink_metadata().is_err() {
                    // A kept path may be deeper than a name (an unencrypted restore keeps
                    // `lead/backend.json` beside the restored chats): its directories first.
                    let made = match to.parent() {
                        Some(p) => std::fs::create_dir_all(p),
                        None => Ok(()),
                    };
                    if let Err(e) = made.and_then(|()| std::fs::rename(&from, &to)) {
                        put_back(&moved);
                        return Err(io(format!("keeping {}", from.display()))(e));
                    }
                    moved.push((*k).to_string());
                }
            }
        }
        let pre = pre_restore_path(dst, stamp);
        if let Err(e) = std::fs::rename(dst, &pre) {
            put_back(&moved);
            return Err(io(format!("moving {} aside", dst.display()))(e));
        }
        kept_copy = Some(pre);
    }
    let placed = match dst.parent() {
        Some(parent) => {
            std::fs::create_dir_all(parent).map_err(io(format!("creating {}", parent.display())))
        }
        None => Ok(()),
    }
    .and_then(|()| {
        std::fs::rename(src, dst).map_err(io(format!("putting {} in place", dst.display())))
    });
    if let Err(e) = placed {
        // Put the live data back rather than leave nothing in its place, with its kept names.
        if let Some(pre) = &kept_copy {
            if let Err(r) = std::fs::rename(pre, dst) {
                tracing::warn!("backup: putting {} back: {r}", dst.display());
            }
        }
        put_back(&moved);
        return Err(e);
    }
    Ok(Swapped {
        pre: kept_copy,
        moved,
    })
}

/// Undo a [`swap_in_tracked`] into `dst` (a later part of the same restore failed): the kept
/// names go back into the safety copy, the restored copy is removed, and the safety copy is put
/// back in place.
pub(crate) fn swap_back(dst: &Path, s: &Swapped) -> Result<(), BackupError> {
    let Some(pre) = &s.pre else {
        // Nothing was there before.
        return remove_any(dst);
    };
    for k in &s.moved {
        let (from, to) = (dst.join(k), pre.join(k));
        if from.symlink_metadata().is_ok() && to.symlink_metadata().is_err() {
            std::fs::rename(&from, &to).map_err(io(format!("moving {} back", from.display())))?;
        }
    }
    let failed = pre_restore_path(dst, "rolled-back");
    std::fs::rename(dst, &failed).map_err(io(format!("moving {} aside", dst.display())))?;
    std::fs::rename(pre, dst).map_err(io(format!("putting {} back", dst.display())))?;
    remove_any(&failed)
}

/// A restored tree from a snapshot (untrusted), made what Melissa expects before it is used:
/// every entry owned by `uid`:`gid`, no setuid, setgid or sticky bit, nothing writable by
/// others, the owner able to read (and enter) it. A symlink, device, FIFO or socket anywhere
/// inside is refused: state is directories and regular files only.
pub(crate) fn normalise_tree(root: &Path, uid: u32, gid: u32) -> Result<(), BackupError> {
    let meta = root
        .symlink_metadata()
        .map_err(io(format!("reading {}", root.display())))?;
    let ft = meta.file_type();
    let owner_bits = if ft.is_dir() {
        0o700
    } else if ft.is_file() {
        0o600
    } else {
        let what = if ft.is_symlink() {
            "a symlink"
        } else {
            "not a file or directory"
        };
        return Err(BackupError::Invalid(format!(
            "{} in the backup is {what}; not using it",
            root.display()
        )));
    };
    if meta.uid() != uid || meta.gid() != gid {
        std::os::unix::fs::lchown(root, Some(uid), Some(gid))
            .map_err(io(format!("setting the owner of {}", root.display())))?;
    }
    let mode = (meta.mode() & 0o777 & !0o002) | owner_bits;
    if meta.mode() & 0o7777 != mode {
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(mode))
            .map_err(io(format!("setting the mode of {}", root.display())))?;
    }
    if ft.is_dir() {
        let entries = std::fs::read_dir(root).map_err(io(format!("reading {}", root.display())))?;
        for e in entries {
            let e = e.map_err(io(format!("reading {}", root.display())))?;
            normalise_tree(&e.path(), uid, gid)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch;
    use std::process::Command;

    #[test]
    fn atomic_writes_replace_and_never_follow_a_symlink() {
        let d = scratch("atomic");
        let p = d.join("a.json");
        write_atomic(&p, b"one", 0o600, false).unwrap();
        write_atomic(&p, b"two", 0o640, true).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        assert_eq!(p.metadata().unwrap().mode() & 0o777, 0o640);
        assert_eq!(read_small(&p, 10).unwrap().as_deref(), Some("two"));
        assert!(read_small(&p, 2).is_err());
        assert_eq!(read_small(&d.join("none"), 10).unwrap(), None);
        std::os::unix::fs::symlink(&p, d.join("link")).unwrap();
        assert!(read_small(&d.join("link"), 10).is_err());
    }

    #[test]
    fn copies_keep_modes_and_links() {
        let d = scratch("copy");
        let src = d.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/key"), "k").unwrap();
        std::fs::set_permissions(src.join("sub/key"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        std::os::unix::fs::symlink("sub/key", src.join("link")).unwrap();
        copy_tree(&src, &d.join("dst")).unwrap();
        let key = d.join("dst/sub/key");
        assert_eq!(std::fs::read_to_string(&key).unwrap(), "k");
        assert_eq!(key.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::read_link(d.join("dst/link")).unwrap(),
            Path::new("sub/key")
        );
    }

    #[test]
    fn a_swap_keeps_the_old_copy_and_the_kept_names() {
        let d = scratch("swap");
        let (src, dst) = (d.join("restored"), d.join("live"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("models")).unwrap();
        std::fs::write(src.join("data"), "old").unwrap();
        std::fs::write(dst.join("data"), "new").unwrap();
        std::fs::write(dst.join("models/m"), "model").unwrap();
        let s = stamp(1_795_835_400);
        assert_eq!(s, "20261128T031000Z");
        // An earlier restore's copy from the same second is never touched.
        let earlier = pre_restore_path(&dst, &s);
        std::fs::create_dir_all(&earlier).unwrap();
        std::fs::write(earlier.join("data"), "earlier").unwrap();
        let pre = swap_in(&src, &dst, &["models"], &s).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("data")).unwrap(), "old");
        assert_eq!(
            std::fs::read_to_string(dst.join("models/m")).unwrap(),
            "model"
        );
        assert!(pre
            .to_string_lossy()
            .ends_with(".pre-restore-20261128T031000Z-2"));
        assert_eq!(std::fs::read_to_string(pre.join("data")).unwrap(), "new");
        assert_eq!(
            std::fs::read_to_string(earlier.join("data")).unwrap(),
            "earlier"
        );
        assert!(!src.exists());
        // A fresh destination is fine too, and keeps nothing.
        std::fs::create_dir_all(&src).unwrap();
        assert_eq!(swap_in(&src, &d.join("new/place"), &[], &s).unwrap(), None);
        assert!(d.join("new/place").is_dir());
    }

    /// Running as root, permissions don't stop a rename: these tests need an ordinary user.
    fn as_root() -> bool {
        // A new file is owned by the effective user.
        scratch("whoami").metadata().unwrap().uid() == 0
    }

    #[test]
    fn a_failed_swap_moves_the_kept_names_back() {
        if as_root() {
            return;
        }
        let d = scratch("swap-fail");
        // The restored copy sits in a directory that can't be changed: it can't be moved out.
        let locked = d.join("locked");
        let (src, dst) = (locked.join("restored"), d.join("live"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("models")).unwrap();
        std::fs::write(dst.join("models/m"), "model").unwrap();
        std::fs::write(dst.join("data"), "live").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = swap_in_tracked(&src, &dst, &["models"], &stamp(1_795_835_400));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(r.is_err());
        // The live data is in place, with its kept name; nothing was left behind.
        assert_eq!(std::fs::read_to_string(dst.join("data")).unwrap(), "live");
        assert_eq!(
            std::fs::read_to_string(dst.join("models/m")).unwrap(),
            "model"
        );
        assert!(!src.join("models").exists());
        assert!(!pre_restore_path(&dst, &stamp(1_795_835_400)).exists());
    }

    #[test]
    fn a_swap_is_undone_with_its_kept_names() {
        let d = scratch("swap-back");
        let (src, dst) = (d.join("restored"), d.join("live"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("models")).unwrap();
        std::fs::write(src.join("data"), "old").unwrap();
        std::fs::write(dst.join("data"), "live").unwrap();
        std::fs::write(dst.join("models/m"), "model").unwrap();
        let s = swap_in_tracked(&src, &dst, &["models"], &stamp(1_795_835_400)).unwrap();
        assert_eq!(s.moved, ["models"]);
        assert_eq!(std::fs::read_to_string(dst.join("data")).unwrap(), "old");
        swap_back(&dst, &s).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("data")).unwrap(), "live");
        assert_eq!(
            std::fs::read_to_string(dst.join("models/m")).unwrap(),
            "model"
        );
        assert!(!s.pre.unwrap().exists());
        // Nothing there before: undone by removing it.
        std::fs::create_dir_all(&src).unwrap();
        let fresh = d.join("fresh");
        let s = swap_in_tracked(&src, &fresh, &[], "x").unwrap();
        swap_back(&fresh, &s).unwrap();
        assert!(!fresh.exists());
    }

    /// An unencrypted restore keeps deeper paths (`lead/backend.json` beside restored chats),
    /// and undoing it puts them back too.
    #[test]
    fn deeper_kept_paths_move_over_and_back() {
        let d = scratch("swap-deep");
        let (src, dst) = (d.join("restored"), d.join("live"));
        std::fs::create_dir_all(src.join("lead")).unwrap();
        std::fs::create_dir_all(dst.join("lead")).unwrap();
        std::fs::create_dir_all(dst.join("agents/a1")).unwrap();
        std::fs::write(src.join("lead/transcript.jsonl"), "backup").unwrap();
        std::fs::write(dst.join("lead/transcript.jsonl"), "live").unwrap();
        std::fs::write(dst.join("lead/backend.json"), "mine").unwrap();
        std::fs::write(dst.join("agents/a1/session.json"), "s").unwrap();
        let keep = ["lead/backend.json", "agents/a1/session.json"];
        let s = swap_in_tracked(&src, &dst, &keep, &stamp(1_795_835_400)).unwrap();
        assert_eq!(s.moved, keep);
        let read = |p: &str| std::fs::read_to_string(dst.join(p)).unwrap();
        assert_eq!(read("lead/transcript.jsonl"), "backup");
        assert_eq!(read("lead/backend.json"), "mine");
        assert_eq!(read("agents/a1/session.json"), "s");
        swap_back(&dst, &s).unwrap();
        assert_eq!(read("lead/transcript.jsonl"), "live");
        assert_eq!(read("lead/backend.json"), "mine");
        assert_eq!(read("agents/a1/session.json"), "s");
    }

    #[test]
    fn a_restored_tree_is_normalised_and_links_are_refused() {
        let d = scratch("normalise");
        let t = d.join("tree");
        std::fs::create_dir_all(t.join("sub")).unwrap();
        std::fs::write(t.join("sub/tool"), "x").unwrap();
        std::fs::write(t.join("open"), "x").unwrap();
        std::fs::write(t.join("locked"), "x").unwrap();
        let mode = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode(&t.join("sub/tool"), 0o6755); // setuid and setgid
        mode(&t.join("open"), 0o666); // writable by anyone
        mode(&t.join("locked"), 0o000); // unreadable for its owner
        mode(&t.join("sub"), 0o1777); // sticky, writable by anyone
        let me = d.metadata().unwrap();
        let (uid, gid) = (me.uid(), me.gid());
        normalise_tree(&t, uid, gid).unwrap();
        let m = |p: &Path| p.symlink_metadata().unwrap().mode() & 0o7777;
        assert_eq!(m(&t.join("sub/tool")), 0o755);
        assert_eq!(m(&t.join("open")), 0o664);
        assert_eq!(m(&t.join("locked")), 0o600);
        assert_eq!(m(&t.join("sub")), 0o775);
        assert_eq!(t.join("open").symlink_metadata().unwrap().uid(), uid);

        // An inner symlink (even to a file inside) and a FIFO are refused.
        std::os::unix::fs::symlink("open", t.join("sub/link")).unwrap();
        assert!(normalise_tree(&t, uid, gid).is_err());
        std::fs::remove_file(t.join("sub/link")).unwrap();
        let made = Command::new("mkfifo").arg(t.join("fifo")).status().unwrap();
        assert!(made.success());
        assert!(normalise_tree(&t, uid, gid).is_err());
    }

    #[test]
    fn safety_copies_go_after_seven_days_only() {
        let d = scratch("prune");
        let made = 1_795_835_400;
        let copy = pre_restore_path(&d.join("vol"), &stamp(made));
        std::fs::create_dir_all(copy.join("x")).unwrap();
        std::fs::create_dir_all(d.join("vol")).unwrap();
        std::fs::create_dir_all(d.join("other.pre-restore-garbage")).unwrap();
        assert!(prune_pre_restore(&d, made + 6 * 86_400).unwrap().is_empty());
        assert_eq!(
            prune_pre_restore(&d, made + 8 * 86_400).unwrap(),
            vec![copy.clone()]
        );
        assert!(!copy.exists());
        assert!(d.join("vol").is_dir());
        assert!(d.join("other.pre-restore-garbage").is_dir());
        assert!(prune_pre_restore(&d.join("none"), made).unwrap().is_empty());
    }

    #[test]
    fn restored_paths_must_stay_inside_and_fifos_are_not_read() {
        let d = scratch("inside");
        let staging = d.join("staging");
        std::fs::create_dir_all(staging.join("var/lib/x")).unwrap();
        inside(&staging, &staging.join("var/lib/x")).unwrap();
        // A symlink on the way out of the staging area.
        std::fs::create_dir_all(d.join("elsewhere/x")).unwrap();
        std::os::unix::fs::symlink(d.join("elsewhere"), staging.join("var/lib/y")).unwrap();
        assert!(inside(&staging, &staging.join("var/lib/y/x")).is_err());
        assert!(inside(&staging, &staging.join("var/lib/y")).is_err());
        assert!(inside(&staging, &staging).is_err());
        assert!(inside(&staging, &staging.join("missing")).is_err());

        let fifo = d.join("fifo");
        let made = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        assert!(read_small(&fifo, 10).is_err());
    }

    #[test]
    fn mount_points_are_other_file_systems() {
        let d = scratch("mount");
        assert!(!is_mount_point(&d).unwrap());
        // /proc is its own file system wherever these tests run.
        assert!(is_mount_point(Path::new("/proc")).unwrap());
        assert!(is_mount_point(&d.join("missing")).is_err());
    }
}
