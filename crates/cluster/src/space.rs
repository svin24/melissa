//! The space check before an app install (owner, 2026-11-28; PLAN Q36): `deploy_app` estimates
//! what the new app needs on the system disk and refuses, before anyone is asked to confirm,
//! when installing it would leave less than the "full" floor free
//! ([`melissa_settings::disk::full_threshold`]: 5 % or 5 GiB, the smaller).
//!
//! The estimate: the requested sizes of the volumes the app doesn't have yet (local-path keeps
//! an uninstalled app's volumes, so bringing it back adds none), plus an allowance for each
//! container image ([`IMAGE_ALLOWANCE`]: image sizes are not known without asking the
//! registry, and Melissa makes no network call for this), plus a margin ([`margin`]).
//! Unknown space (no `drives.json` and `statvfs` fails) refuses nothing.
//!
//! Installing on another drive is not built yet (PLAN, "Install on another drive"): the
//! refusal names the drives with room so the agent can tell the owner, and says so.

use std::{path::PathBuf, sync::Arc};

use melissa_agent::tools::ToolError;
use melissa_appspec::{binary_quantity, namespace_of, AppSpec};
use melissa_settings::disk::{full_threshold, size_words, DiskProbe, Drives, Space};

use crate::render::pvc_name;

const GIB: u64 = 1024 * 1024 * 1024;
/// Counted for each container image (size unknown before the pull).
pub const IMAGE_ALLOWANCE: u64 = GIB;
/// Where local-path keeps volumes (`pvc-<uid>_<namespace>_<claim>`).
pub const LOCAL_PATH_ROOT: &str = "/var/lib/rancher/k3s/storage";

/// Safety margin on top of the estimate: 10 %, at least 1 GiB.
pub fn margin(subtotal: u64) -> u64 {
    (subtotal / 10).max(GIB)
}

/// An install refused for space, for the owner's Needs attention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceRefusal {
    pub app: String,
    /// Estimated bytes the install needs (volumes + images + margin).
    pub needed: u64,
    /// The system disk's free and total bytes.
    pub free: u64,
    pub total: u64,
    /// The drive with the most room, if the host reports one: (name, free bytes).
    pub drive: Option<(String, u64)>,
    /// An update of an installed app (else an install).
    pub update: bool,
}

/// Called once per refused install.
pub type SpaceRefusedFn = Arc<dyn Fn(&SpaceRefusal) + Send + Sync>;
/// The system disk's space and the host's drives (either may be unknown).
pub type SpaceProbeFn = Arc<dyn Fn() -> (Option<Space>, Option<Drives>) + Send + Sync>;
/// Whether app `namespace`'s volume claim `claim` already has data on this device.
pub type VolumeExistsFn = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// The check's inputs (injectable for tests) and the hook for refusals.
#[derive(Clone)]
pub struct DiskCheck {
    pub probe: SpaceProbeFn,
    pub volume_exists: VolumeExistsFn,
    /// Told about each refusal (Needs attention). `None`: nobody.
    pub on_refused: Option<SpaceRefusedFn>,
}

impl DiskCheck {
    /// This device: `drives.json`, else `statvfs` on k3s's data directory; local-path's
    /// volume directories.
    pub fn system() -> Self {
        let disk = DiskProbe::system();
        Self {
            probe: Arc::new(move || {
                let drives = disk.drives();
                (disk.system_space(drives.as_ref()), drives)
            }),
            volume_exists: Arc::new(|ns, claim| {
                local_path_has(&PathBuf::from(LOCAL_PATH_ROOT), ns, claim)
            }),
            on_refused: None,
        }
    }

    /// Refuse installing `spec` as `app` when it would not fit (see the module docs).
    pub fn check(&self, app: &str, spec: &AppSpec) -> Result<(), ToolError> {
        let containers = spec.containers.len();
        let images = (containers as u64).saturating_mul(IMAGE_ALLOWANCE);
        self.decide(
            app,
            false,
            self.new_volumes(app, spec),
            images,
            &format!(
                "images about {} for {containers} container{}",
                size_words(images),
                if containers == 1 { "" } else { "s" }
            ),
        )
    }

    /// Refuse bringing back an uninstalled `app` without a new spec (its volumes are still
    /// there; its images may have been removed): one image allowance.
    pub fn check_existing(&self, app: &str) -> Result<(), ToolError> {
        self.decide(
            app,
            false,
            0,
            IMAGE_ALLOWANCE,
            &format!("images about {}", size_words(IMAGE_ALLOWANCE)),
        )
    }

    /// Refuse an update of `app` to `spec` whose new volumes would not fit. Only new volumes
    /// count (an update replaces its images); an update adding none is never refused.
    pub fn check_update(&self, app: &str, spec: &AppSpec) -> Result<(), ToolError> {
        let volumes = self.new_volumes(app, spec);
        if volumes == 0 {
            return Ok(());
        }
        self.decide(app, true, volumes, 0, "no new images counted")
    }

    /// The requested sizes of `spec`'s volumes that `app` doesn't have yet.
    fn new_volumes(&self, app: &str, spec: &AppSpec) -> u64 {
        let ns = namespace_of(app);
        spec.volumes
            .iter()
            .filter(|v| !(self.volume_exists)(&ns, &pvc_name(app, &v.name)))
            .filter_map(|v| binary_quantity(&v.size))
            .fold(0u64, u64::saturating_add)
    }

    /// Refuse when `volumes` + `images` + the margin would leave less than the floor free.
    fn decide(
        &self,
        app: &str,
        update: bool,
        volumes: u64,
        images: u64,
        image_words: &str,
    ) -> Result<(), ToolError> {
        let subtotal = volumes.saturating_add(images);
        let margin = margin(subtotal);
        let needed = subtotal.saturating_add(margin);
        let (system, drives) = (self.probe)();
        let Some(space) = system else {
            return Ok(());
        };
        let floor = full_threshold(space.total);
        if space.free >= needed && space.free - needed >= floor {
            return Ok(());
        }
        let room = drives
            .as_ref()
            .map(|d| d.with_room(needed))
            .unwrap_or_default();
        let drive = room.first().map(|d| (d.name(), d.free_bytes.unwrap_or(0)));
        if let Some(hook) = &self.on_refused {
            hook(&SpaceRefusal {
                app: app.to_string(),
                needed,
                free: space.free,
                total: space.total,
                drive: drive.clone(),
                update,
            });
        }
        let mut text = format!(
            "{}: not enough space on the system disk for `{app}`. Free: {} of {}; \
             needed about {} (new volumes {}, {image_words}, margin {}); Melissa keeps at \
             least {} free so the apps already installed can keep writing.",
            if update {
                "not updated"
            } else {
                "not deployed"
            },
            size_words(space.free),
            size_words(space.total),
            size_words(needed),
            size_words(volumes),
            size_words(margin),
            size_words(floor),
        );
        let names: Vec<String> = room
            .iter()
            .map(|d| {
                let mut s = format!(
                    "{} ({} free",
                    d.name(),
                    size_words(d.free_bytes.unwrap_or(0))
                );
                if d.backup {
                    s.push_str(", also the backup drive");
                }
                s.push(')');
                s
            })
            .collect();
        if !names.is_empty() {
            text.push_str(&format!(" Drives with room: {}.", names.join(", ")));
        }
        text.push_str(
            " Installing an app on another drive is not possible yet. Nothing was changed. \
             Tell the user these numbers in plain words: they can free space (Usage shows \
             what uses it) and ask again. Do not retry with smaller volumes unless the user \
             asks for that.",
        );
        Err(ToolError::Failed(text))
    }
}

/// local-path's directory for `claim` in namespace `ns` exists under `root`.
fn local_path_has(root: &std::path::Path, ns: &str, claim: &str) -> bool {
    let suffix = format!("_{ns}_{claim}");
    std::fs::read_dir(root).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("pvc-") && n.ends_with(&suffix))
        })
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn spec(volumes: &[(&str, &str)], containers: usize) -> AppSpec {
        let vols: Vec<_> = volumes
            .iter()
            .map(|(n, s)| serde_json::json!({"name": n, "size": s}))
            .collect();
        let mounts: Vec<_> = volumes
            .iter()
            .map(|(n, _)| serde_json::json!({"volume": n, "path": format!("/data/{n}")}))
            .collect();
        let ctrs: Vec<_> = (0..containers)
            .map(|i| {
                let mut c = serde_json::json!({"name": format!("c{i}"), "image": "docker.io/library/nginx:1.27"});
                if i == 0 {
                    c["mounts"] = serde_json::json!(mounts);
                }
                c
            })
            .collect();
        AppSpec::from_json(&serde_json::json!({
            "description": "test", "containers": ctrs, "volumes": vols,
        }))
        .unwrap()
    }

    fn check(
        free: u64,
        total: u64,
        drives: Option<Drives>,
    ) -> (DiskCheck, Arc<Mutex<Vec<SpaceRefusal>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let c = DiskCheck {
            probe: Arc::new(move || (Some(Space { free, total }), drives.clone())),
            volume_exists: Arc::new(|_, claim| claim == "notes-old"),
            on_refused: Some(Arc::new(move |r| s.lock().unwrap().push(r.clone()))),
        };
        (c, seen)
    }

    #[test]
    fn quantities_and_margin() {
        assert_eq!(binary_quantity("512Mi"), Some(512 << 20));
        assert_eq!(binary_quantity("20Gi"), Some(20 * GIB));
        assert_eq!(binary_quantity("1Ti"), Some(1 << 40));
        assert_eq!(binary_quantity("10G"), None);
        assert_eq!(margin(GIB), GIB);
        assert_eq!(margin(30 * GIB), 3 * GIB);
    }

    #[test]
    fn room_passes_and_unknown_passes() {
        let (c, seen) = check(100 * GIB, 500 * GIB, None);
        c.check("notes", &spec(&[("data", "20Gi")], 1)).unwrap();
        let unknown = DiskCheck {
            probe: Arc::new(|| (None, None)),
            on_refused: None,
            ..c.clone()
        };
        unknown
            .check("notes", &spec(&[("data", "4Ti")], 1))
            .unwrap();
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn a_full_disk_refuses_with_numbers_and_drives() {
        let drives: Drives = serde_json::from_str(
            r#"{"drives":[{"id":"sda","label":"WD Elements","size_bytes":2199023255552,
                "free_bytes":2000000000000,"connected":true,"usable":true,"backup":true}]}"#,
        )
        .unwrap();
        let (c, seen) = check(12 * GIB, 500 * GIB, Some(drives));
        let err = c
            .check("nextcloud", &spec(&[("data", "20Gi")], 2))
            .unwrap_err()
            .to_string();
        // 20 GiB + 2 × 1 GiB + 2.2 GiB margin.
        for want in [
            "`nextcloud`",
            "Free: 12 GiB of 500 GiB",
            "needed about 24 GiB",
            "volumes 20 GiB",
            "images about 2.0 GiB for 2 containers",
            "at least 5.0 GiB free",
            "WD Elements (1863 GiB free, also the backup drive)",
            "not possible yet",
            "Nothing was changed",
        ] {
            assert!(err.contains(want), "{want}: {err}");
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "hook called once");
        assert_eq!(seen[0].app, "nextcloud");
        assert_eq!(seen[0].free, 12 * GIB);
        assert_eq!(
            seen[0].drive.as_ref().map(|d| d.0.as_str()),
            Some("WD Elements")
        );
    }

    #[test]
    fn volumes_kept_from_an_uninstall_dont_count() {
        // 9 GiB free of 100 GiB: floor 5 GiB. A 20 GiB volume that already exists adds nothing.
        let (c, _) = check(9 * GIB, 100 * GIB, None);
        c.check("notes", &spec(&[("old", "20Gi")], 1)).unwrap();
        let err = c.check("notes", &spec(&[("new", "20Gi")], 1)).unwrap_err();
        assert!(err.to_string().contains("not enough space"), "{err}");
        // Even when it fits, an install that ends under the floor is refused.
        // 3 + 1 + 1 = 5 GiB would fit in 9, but leave 4 under the 5 GiB floor.
        assert!(c.check("notes", &spec(&[("new", "3Gi")], 1)).is_err());
        c.check("notes", &spec(&[("new", "2Gi")], 1)).unwrap();
    }

    #[test]
    fn updates_count_new_volumes_and_a_comeback_counts_an_image() {
        // 9 GiB free of 100 GiB: floor 5 GiB.
        let (c, seen) = check(9 * GIB, 100 * GIB, None);
        // No new volume: never refused, even this close to the floor.
        c.check_update("notes", &spec(&[("old", "20Gi")], 3))
            .unwrap();
        // A new 3 GiB volume: 3 + 1 margin leaves 5, at the floor; 4 GiB doesn't.
        c.check_update("notes", &spec(&[("new", "3Gi")], 1))
            .unwrap();
        let err = c
            .check_update("notes", &spec(&[("new", "4Gi")], 1))
            .unwrap_err()
            .to_string();
        assert!(err.contains("not updated:"), "{err}");
        assert!(err.contains("new volumes 4.0 GiB"), "{err}");
        assert!(seen.lock().unwrap()[0].update);
        // Back without a spec: 1 GiB image + 1 GiB margin.
        c.check_existing("notes").unwrap();
        let (tight, seen) = check(6 * GIB, 100 * GIB, None);
        let err = tight.check_existing("notes").unwrap_err().to_string();
        assert!(
            err.contains("not deployed:") && err.contains("images about 1.0 GiB"),
            "{err}"
        );
        assert!(!seen.lock().unwrap()[0].update);
    }

    #[test]
    fn local_path_directories_are_matched_by_namespace_and_claim() {
        let root = std::env::temp_dir().join(format!("melissa-lp-{}", std::process::id()));
        std::fs::create_dir_all(root.join("pvc-1234_app-notes_notes-data")).unwrap();
        assert!(local_path_has(&root, "app-notes", "notes-data"));
        assert!(!local_path_has(&root, "app-notes", "notes-db"));
        assert!(!local_path_has(&root, "app-other", "notes-data"));
        assert!(!local_path_has(
            &root.join("missing"),
            "app-notes",
            "notes-data"
        ));
        std::fs::remove_dir_all(&root).ok();
    }
}
