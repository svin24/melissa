#![forbid(unsafe_code)]
//! What the container host's helper (`packaging/container/host/melissa-host-update`, root on the
//! host) reports about the host, read inside the container. The container never looks at the
//! host's devices itself (docs/DECISIONS.md 2026-11-28: no udev inside).
//!
//! `drives.json` ([`Drives`], [`DRIVES_FILE`]): every filesystem the host could back up to, the
//! backup drive Melissa uses (also while it is unplugged), whether this container sees the
//! drives (`drives_shared`), and the size and free space of the filesystem holding Melissa's
//! `/var` (k3s's storage) for the disk check. The helper writes it when asked
//! ([`DriveRequest::Scan`]), after every drive request, at every container start and with the
//! daily update check. Format 1; the helper only ever adds fields, and a newer format is refused
//! ([`HostStatusError::Newer`]) rather than half read.
//!
//! Requests ([`DriveRequest`]) are empty files with fixed names in the update request directory
//! ([`REQUEST_DIR`]); the helper acts on nothing else and checks a drive id against lsblk's list
//! before it is used anywhere. Design: docs/design/BACKUPS-2026-11-28.md, "Drives".

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The host helper's status directory, read-only inside the container.
pub const STATUS_DIR: &str = "/run/melissa-update";
/// The drive list.
pub const DRIVES_FILE: &str = "/run/melissa-update/drives.json";
/// Where the server leaves requests for the host helper (the same directory as for updates).
pub const REQUEST_DIR: &str = "/run/melissa-update-request";
/// Where the backup drive appears inside the container: `<this>/<filesystem UUID>`. The same
/// directory `melissa_backup::DRIVES_DIR` accepts targets below.
pub const CONTAINER_DRIVES_DIR: &str = "/run/melissa-backup";
/// The `drives.json` format this reader knows.
pub const DRIVES_FORMAT: u32 = 1;
/// A larger file is not the helper's.
const MAX_BYTES: u64 = 1 << 20;

#[derive(Debug, thiserror::Error)]
pub enum HostStatusError {
    #[error("could not read {0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("drives.json is not valid: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("drives.json has format {0}, newer than this Melissa knows ({DRIVES_FORMAT}): update Melissa")]
    Newer(u32),
    #[error("drives.json is larger than {MAX_BYTES} bytes")]
    TooLarge,
    #[error("not a drive id: {0:?}")]
    BadId(String),
}

/// `drives.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drives {
    pub format: u32,
    /// When the helper wrote it (Unix seconds).
    pub updated: u64,
    pub drives: Vec<Drive>,
    /// The running container sees the host's drive directory at [`CONTAINER_DRIVES_DIR`] with
    /// mounts propagating in. False: the install predates it; the page says "re-run install.sh".
    #[serde(default)]
    pub drives_shared: bool,
    /// The filesystem holding Melissa's `/var` volume (k3s's storage), for the disk check.
    #[serde(default)]
    pub system_size_bytes: Option<u64>,
    #[serde(default)]
    pub system_free_bytes: Option<u64>,
    /// The outcome of the last drive request.
    #[serde(default)]
    pub last: Option<DriveAction>,
}

/// One filesystem on the host (a partition, a whole-disk filesystem, an opened encrypted volume).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drive {
    /// The filesystem UUID as lsblk shows it (`ABCD-1234` for vfat and exfat, 16 hex digits for
    /// NTFS). The id of requests and the name of its directory.
    pub id: String,
    pub label: Option<String>,
    /// The disk's model.
    pub model: Option<String>,
    pub size_bytes: u64,
    /// Free space while it is mounted; for the backup drive the value seen last ([`Drive::free_at`]).
    pub free_bytes: Option<u64>,
    /// lsblk's name: `ext4`, `xfs`, `btrfs`, `exfat`, `ntfs`, `vfat`, `crypto_LUKS`, ...
    pub fstype: String,
    /// `usb`, `sata`, `nvme`, `mmc`, ... or `unknown`.
    pub transport: String,
    pub removable: bool,
    pub connected: bool,
    /// On the disk with the host's `/`, `/var` or Melissa's volume (every device of such a
    /// multi-device btrfs), or the host's own mount ([`Reason::InUse`]): never a backup target.
    pub system: bool,
    /// The drive Melissa backs up to.
    pub backup: bool,
    /// May become the backup drive (exFAT and NTFS included: see [`Drive::fs_warning`]).
    pub usable: bool,
    pub reason: Option<Reason>,
    /// The backup drive's place inside the container (also while unplugged); use
    /// [`Drive::target`], which checks it.
    pub container_path: Option<String>,
    /// When `free_bytes` was measured (Unix seconds).
    #[serde(default)]
    pub free_at: Option<u64>,
    /// Where else on the host it is mounted (the desktop's `/run/media/...`, the owner's own).
    #[serde(default)]
    pub mounted_at: Vec<String>,
    /// Melissa's own mount is active now (the automount unmounts it when idle).
    #[serde(default)]
    pub melissa_mounted: bool,
}

/// Why a drive is not usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    System,
    /// Mounted by the host somewhere of its own (the owner's data disk at `/home`, `/srv`, ...;
    /// not the desktop's `/run/media`): `system` is true as well.
    InUse,
    TooSmall,
    UnsupportedFs,
    NotConnected,
    ReadOnly,
    /// A reason a newer helper knows: not usable all the same.
    #[serde(other)]
    Other,
}

/// The outcome of the last drive request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveAction {
    /// `use` or `forget`.
    pub action: String,
    pub ok: bool,
    pub at: u64,
    pub id: Option<String>,
    pub message: String,
    /// Refused because something was busy (a backup running, another drive action): try again
    /// later.
    #[serde(default)]
    pub busy: bool,
}

impl Drives {
    /// The drive Melissa backs up to, if one was chosen.
    pub fn backup_drive(&self) -> Option<&Drive> {
        self.drives.iter().find(|d| d.backup)
    }

    /// Drives the owner may choose (usable, not the current one).
    pub fn candidates(&self) -> impl Iterator<Item = &Drive> {
        self.drives.iter().filter(|d| d.usable && !d.backup)
    }
}

impl Drive {
    /// Works, but without Unix permissions and less robust against unplugging mid-write: the
    /// page says so before the owner picks it.
    pub fn fs_warning(&self) -> bool {
        matches!(self.fstype.as_str(), "exfat" | "ntfs")
    }

    /// The backup target inside the container, `<CONTAINER_DRIVES_DIR>/<id>`, only when the
    /// helper's `container_path` is exactly that and the id is well formed.
    pub fn target(&self) -> Option<PathBuf> {
        let path = self.container_path.as_deref()?;
        let want = format!("{CONTAINER_DRIVES_DIR}/{}", self.id);
        (valid_id(&self.id) && path == want).then(|| PathBuf::from(want))
    }
}

/// A request for the host helper: an empty file with this name in [`REQUEST_DIR`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveRequest {
    /// Write `drives.json` again.
    Scan,
    /// Back up to this drive (its [`Drive::id`]) from now on, in place of the one before.
    Use(String),
    /// Back up to no drive (the backups on it stay).
    Forget,
}

impl DriveRequest {
    /// The request file's name; refuses an id the helper would refuse anyway.
    pub fn file_name(&self) -> Result<String, HostStatusError> {
        Ok(match self {
            DriveRequest::Scan => "drives-scan".into(),
            DriveRequest::Forget => "backup-drive-forget".into(),
            DriveRequest::Use(id) if valid_id(id) => format!("backup-drive-use-{id}"),
            DriveRequest::Use(id) => return Err(HostStatusError::BadId(id.clone())),
        })
    }
}

/// The ids the helper accepts: ASCII letters, digits and dashes, at most 64.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Parse `drives.json`; a newer format is refused, unknown fields are ignored.
pub fn parse(text: &str) -> Result<Drives, HostStatusError> {
    #[derive(Deserialize)]
    struct Head {
        format: u32,
    }
    let head: Head = serde_json::from_str(text)?;
    if head.format > DRIVES_FORMAT {
        return Err(HostStatusError::Newer(head.format));
    }
    Ok(serde_json::from_str(text)?)
}

/// Read `drives.json` at `path`; `None` when there is none (an older host helper, or not in the
/// container).
pub fn read(path: &Path) -> Result<Option<Drives>, HostStatusError> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(HostStatusError::Io(path.into(), e)),
    };
    let mut text = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| HostStatusError::Io(path.into(), e))?;
    if text.len() as u64 > MAX_BYTES {
        return Err(HostStatusError::TooLarge);
    }
    parse(&text).map(Some)
}

pub mod network;

#[cfg(test)]
mod tests;
