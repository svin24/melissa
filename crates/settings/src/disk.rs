//! Free space on the system disk and the drives the host knows (owner, 2026-11-28: Needs
//! attention's low-disk items and the space check before an app install).
//!
//! - The host helper writes `drives.json` ([`DRIVES_FILE`], read-only in the container):
//!   `{drives: [{id, label, model, size_bytes, free_bytes, fstype, connected, system, backup,
//!   usable, reason, container_path}], system_free_bytes, system_size_bytes, drives_shared}`.
//!   It may be missing (no helper, a from-source run, an older host): then drives are unknown
//!   and the system disk is measured here with `statvfs` on k3s's data directory (images and
//!   app data), else `/var`, else `/`.
//! - Levels ([`Level`]): low (honey) under 15 % or 20 GiB free, full (red) under 5 % or
//!   5 GiB free, whichever threshold is smaller (so a big disk isn't "low" with hundreds of
//!   GiB free, and a small one isn't "full" while it still has room).

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use serde::Deserialize;

/// Where the host helper reports the drives (read-only bind mount, like the update status).
pub const DRIVES_FILE: &str = "/run/melissa-update/drives.json";
/// Where the system disk is measured without `drives.json`, first existing wins: k3s's data
/// directory holds the images and the apps' volumes.
pub const SYSTEM_PATHS: &[&str] = &["/var/lib/rancher/k3s", "/var", "/"];

const GIB: u64 = 1024 * 1024 * 1024;
const MAX_DRIVES_BYTES: u64 = 256 * 1024;

/// Free and total bytes of one filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

/// How full the system disk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    /// Under [`low_threshold`]: honey.
    Low,
    /// Under [`full_threshold`]: red, apps start failing to write.
    Full,
}

/// Free bytes under which the disk is low: 15 % or 20 GiB, the smaller.
pub fn low_threshold(total: u64) -> u64 {
    (total / 100).saturating_mul(15).min(20 * GIB)
}

/// Free bytes under which the disk is full: 5 % or 5 GiB, the smaller.
pub fn full_threshold(total: u64) -> u64 {
    (total / 100).saturating_mul(5).min(5 * GIB)
}

impl Space {
    pub fn level(&self) -> Level {
        if self.total == 0 {
            Level::Ok
        } else if self.free < full_threshold(self.total) {
            Level::Full
        } else if self.free < low_threshold(self.total) {
            Level::Low
        } else {
            Level::Ok
        }
    }
}

/// One drive as the host helper reports it. Every field may be missing (an older helper).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Drive {
    pub id: String,
    pub label: Option<String>,
    pub model: Option<String>,
    pub size_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub fstype: Option<String>,
    pub connected: bool,
    /// The disk Melissa's system and `/var` are on.
    pub system: bool,
    /// The backup drive.
    pub backup: bool,
    /// Melissa may put app data on it.
    pub usable: bool,
    /// Why not usable (the helper's words).
    pub reason: Option<String>,
    /// Where the container sees it, when it is shared into the container.
    pub container_path: Option<PathBuf>,
}

impl Drive {
    /// The name people know it by: its label, else its model, else its id.
    pub fn name(&self) -> String {
        let pick = |v: &Option<String>| {
            v.as_deref()
                .map(|s| crate::clean_text(s, 60))
                .filter(|s| !s.is_empty())
        };
        pick(&self.label)
            .or_else(|| pick(&self.model))
            .unwrap_or_else(|| crate::clean_text(&self.id, 60))
    }
}

/// What `drives.json` says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Drives {
    pub drives: Vec<Drive>,
    pub system_free_bytes: Option<u64>,
    pub system_size_bytes: Option<u64>,
    /// Drives are shared into the container (app data can go there).
    pub drives_shared: bool,
}

impl Drives {
    /// The system disk's space, when the helper measured it.
    pub fn system(&self) -> Option<Space> {
        match (self.system_free_bytes, self.system_size_bytes) {
            (Some(free), Some(total)) if total > 0 => Some(Space { free, total }),
            _ => None,
        }
    }

    /// Connected drives other than the system disk that could hold `needed` more bytes and
    /// stay above the full threshold, the one with the most room first.
    pub fn with_room(&self, needed: u64) -> Vec<&Drive> {
        let mut out: Vec<&Drive> = self
            .drives
            .iter()
            .filter(|d| d.connected && d.usable && !d.system)
            .filter(|d| match (d.free_bytes, d.size_bytes) {
                (Some(free), Some(total)) => {
                    free.saturating_sub(needed) >= full_threshold(total) && free >= needed
                }
                _ => false,
            })
            .collect();
        out.sort_by_key(|d| std::cmp::Reverse(d.free_bytes.unwrap_or(0)));
        out
    }
}

/// Read `drives.json` at `path`. Missing, unreadable or not valid: `None` (unknown).
pub fn read_drives(path: &Path) -> Option<Drives> {
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_DRIVES_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > MAX_DRIVES_BYTES {
        return None;
    }
    serde_json::from_str(&text).ok()
}

/// Space of the filesystem holding `path` (`statvfs`; what an unprivileged user may use).
pub fn statvfs_space(path: &Path) -> Option<Space> {
    let st = rustix::fs::statvfs(path).ok()?;
    let unit = st.f_frsize;
    Some(Space {
        free: st.f_bavail.saturating_mul(unit),
        total: st.f_blocks.saturating_mul(unit),
    })
    .filter(|s| s.total > 0)
}

/// Where Melissa looks for the disk facts. Tests point it at fixtures.
#[derive(Debug, Clone)]
pub struct DiskProbe {
    pub drives_file: PathBuf,
    pub system_paths: Vec<PathBuf>,
}

impl DiskProbe {
    pub fn system() -> Self {
        Self {
            drives_file: PathBuf::from(DRIVES_FILE),
            system_paths: SYSTEM_PATHS.iter().map(PathBuf::from).collect(),
        }
    }

    /// The drives, if the host reports them.
    pub fn drives(&self) -> Option<Drives> {
        read_drives(&self.drives_file)
    }

    /// The system disk: the host helper's numbers, else `statvfs` on the first existing
    /// system path. `drives`: what [`DiskProbe::drives`] returned.
    pub fn system_space(&self, drives: Option<&Drives>) -> Option<Space> {
        drives.and_then(Drives::system).or_else(|| {
            self.system_paths
                .iter()
                .filter(|p| p.is_dir())
                .find_map(|p| statvfs_space(p))
        })
    }
}

/// `12 GiB`, `3.4 GiB`: the same binary units as the rest of Melissa.
pub fn size_words(bytes: u64) -> String {
    melissa_agent::attachments::gib_size(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_use_the_smaller_threshold() {
        // 500 GiB: low under 20 GiB (not 75), full under 5 GiB (not 25).
        let total = 500 * GIB;
        let at = |free| Space { free, total }.level();
        assert_eq!(at(21 * GIB), Level::Ok);
        assert_eq!(at(19 * GIB), Level::Low);
        assert_eq!(at(6 * GIB), Level::Low);
        assert_eq!(at(4 * GIB), Level::Full);
        // 32 GiB: low under 4.8 GiB, full under 1.6 GiB.
        let total = 32 * GIB;
        let at = |free| Space { free, total }.level();
        assert_eq!(at(5 * GIB), Level::Ok);
        assert_eq!(at(4 * GIB), Level::Low);
        assert_eq!(at(GIB), Level::Full);
        assert_eq!(
            Space { free: 0, total: 0 }.level(),
            Level::Ok,
            "unknown size"
        );
    }

    #[test]
    fn drives_file_is_read_defensively() {
        let dir = std::env::temp_dir().join(format!("melissa-drives-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drives.json");
        assert_eq!(read_drives(&path), None, "missing: unknown");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_drives(&path), None, "garbage: unknown");
        std::fs::write(
            &path,
            r#"{"drives":[
                {"id":"sda","label":"WD Elements","size_bytes":2000000000000,"free_bytes":1900000000000,
                 "connected":true,"usable":true,"backup":true,"container_path":"/run/melissa-drives/sda",
                 "future_field":1},
                {"id":"sdb","model":"Tiny","size_bytes":16000000000,"free_bytes":1000000000,"connected":true,"usable":true},
                {"id":"nvme0","system":true,"connected":true,"usable":true,"size_bytes":1,"free_bytes":1},
                {"id":"sdc","connected":false,"usable":true,"size_bytes":4000000000000,"free_bytes":4000000000000}
              ],"system_free_bytes":12000000000,"system_size_bytes":500000000000,"drives_shared":true}"#,
        )
        .unwrap();
        let d = read_drives(&path).unwrap();
        assert_eq!(d.drives.len(), 4);
        assert_eq!(
            d.system(),
            Some(Space {
                free: 12_000_000_000,
                total: 500_000_000_000
            })
        );
        let room = d.with_room(20 * GIB);
        assert_eq!(
            room.len(),
            1,
            "only the connected, usable, non-system drive with room"
        );
        assert_eq!(room[0].name(), "WD Elements");
        assert!(room[0].backup);
        assert_eq!(d.drives[1].name(), "Tiny");
        // The probe prefers the helper's numbers over statvfs.
        let probe = DiskProbe {
            drives_file: path.clone(),
            system_paths: vec![dir.clone()],
        };
        let drives = probe.drives();
        assert_eq!(probe.system_space(drives.as_ref()), d.system());
        std::fs::remove_file(&path).unwrap();
        assert!(
            probe.system_space(probe.drives().as_ref()).is_some(),
            "statvfs fallback"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
