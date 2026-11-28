//! The apps a whole-device restore couldn't put back because the fresh cluster doesn't have
//! them (owner decision 2026-11-28, PLAN Q113 (d), Option A): root writes their checked specs to
//! `reinstall.json` in the status directory; the server asks the owner once for the whole list,
//! deploys each through its normal deploy path, then asks `restore-<app>@<t>`.
//!
//! Everything here comes from a backup, so from a drive that may have been changed while it
//! was away. Root checks each app's `app.json` ([`crate::apps::AppExport::parse`]: names,
//! paths, labels and annotations) and the spec in it ([`AppSpec::from_text`]: the spec
//! language's own checks) before it lists the app; the server reads the file again with
//! [`load_reinstall`], which repeats the checks and drops what fails them. Deploying runs the
//! server's checks once more (isolation, ports, disk, links).

use std::path::Path;

use melissa_appspec::{valid_app_name, AppSpec};
use melissa_cluster::render::{INSTALLED_FOR_ANNOTATION, OWNER_AGENT_LABEL};
use serde::{Deserialize, Serialize};

use crate::{apps::AppExport, fsutil, BackupError};

pub const REINSTALL_FILE: &str = "reinstall.json";
pub const REINSTALL_FORMAT: u32 = 1;
const MAX_REINSTALL_BYTES: u64 = 8 * 1024 * 1024;
const MAX_APPS: usize = 256;
/// A spec as `app.json` may hold it ([`crate::apps`]'s limit).
const MAX_SPEC_BYTES: usize = 256 * 1024;
/// An agent id or a person's account id, as the backup recorded it.
const MAX_ID_LEN: usize = 128;

/// `reinstall.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reinstall {
    pub format: u32,
    /// When root wrote it (Unix seconds).
    pub created: i64,
    /// The run the device was restored from: each app's data comes from it.
    pub time: i64,
    /// The backups are encrypted. When they aren't (or it isn't said), anyone who had the drive
    /// could have changed the specs: the server asks again for each app that would run without
    /// gVisor.
    #[serde(default)]
    pub encrypted: bool,
    pub apps: Vec<ReinstallApp>,
    /// Apps of the run that can't be offered, with why (fixed words).
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
}

/// One app to deploy again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReinstallApp {
    pub name: String,
    /// The app's spec as the backup holds it (it parsed as an [`AppSpec`]).
    pub spec: String,
    /// The agent that looked after the workspace (`melissa.io/owner-agent`), if any. The server
    /// keeps it only when that agent exists after the restore.
    #[serde(default)]
    pub agent: Option<String>,
    /// The person the app was installed for (`melissa.io/installed-for`), if any. The server
    /// keeps it only when that person exists after the restore; otherwise the owner.
    #[serde(default)]
    pub installed_for: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub name: String,
    pub why: String,
}

/// An agent or person id from a backup: short, plain characters only.
fn id_ok(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= MAX_ID_LEN
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// The entry for `app` from its backed-up `app.json` (already read; at most 1 MiB): the export
/// checked ([`AppExport::parse`]), its app name the one asked for, its spec there and valid.
pub fn entry_of(app: &str, export_text: &str, storage_root: &Path) -> Result<ReinstallApp, String> {
    if !valid_app_name(app) {
        return Err("not an app name".into());
    }
    let export = AppExport::parse(export_text, storage_root).map_err(|e| e.to_string())?;
    if export.app != app {
        return Err("the backup names another app".into());
    }
    let spec = export
        .spec
        .ok_or_else(|| "the backup holds no spec for it".to_string())?;
    check_spec(&spec)?;
    Ok(ReinstallApp {
        name: app.to_string(),
        spec,
        agent: export
            .labels
            .get(OWNER_AGENT_LABEL)
            .filter(|v| id_ok(v))
            .cloned(),
        installed_for: export
            .annotations
            .get(INSTALLED_FOR_ANNOTATION)
            .filter(|v| id_ok(v))
            .cloned(),
    })
}

fn check_spec(spec: &str) -> Result<(), String> {
    if spec.len() > MAX_SPEC_BYTES {
        return Err("its spec is too large".into());
    }
    AppSpec::from_text(spec)
        .map(|_| ())
        .map_err(|_| "its spec doesn't pass Melissa's checks".to_string())
}

/// Write `reinstall.json` into `dir` atomically, readable by the directory's group.
pub fn save(dir: &Path, list: &Reinstall) -> Result<(), BackupError> {
    let mut l = list.clone();
    l.format = REINSTALL_FORMAT;
    let text = serde_json::to_vec_pretty(&l).map_err(|e| BackupError::Failed(e.to_string()))?;
    fsutil::write_atomic(&dir.join(REINSTALL_FILE), &text, 0o640, true)
}

/// Read `reinstall.json` in `dir` (the server's side); `None` when there is none. Too large,
/// not JSON, a format this version doesn't know or no run time: an error. Apps that fail a
/// check are dropped: not an app name, listed twice, a spec that doesn't parse, an agent or
/// person id that isn't one (those two are dropped alone). At most [`MAX_APPS`].
pub fn load_reinstall(dir: &Path) -> Result<Option<Reinstall>, BackupError> {
    let Some(text) = fsutil::read_small(&dir.join(REINSTALL_FILE), MAX_REINSTALL_BYTES)? else {
        return Ok(None);
    };
    let bad = |why: &str| BackupError::Invalid(format!("reinstall list: {why}"));
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| bad("not readable"))?;
    let format = value
        .get("format")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| bad("no format"))?;
    if format != u64::from(REINSTALL_FORMAT) {
        return Err(bad("a format this Melissa doesn't read"));
    }
    let time = value
        .get("time")
        .and_then(serde_json::Value::as_i64)
        .filter(|t| *t > 0)
        .ok_or_else(|| bad("no run time"))?;
    let created = value
        .get("created")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let mut apps: Vec<ReinstallApp> = Vec::new();
    for a in value
        .get("apps")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Ok(mut a) = serde_json::from_value::<ReinstallApp>(a.clone()) else {
            continue;
        };
        if !valid_app_name(&a.name)
            || apps.iter().any(|o| o.name == a.name)
            || check_spec(&a.spec).is_err()
            || apps.len() >= MAX_APPS
        {
            continue;
        }
        a.agent = a.agent.filter(|v| id_ok(v));
        a.installed_for = a.installed_for.filter(|v| id_ok(v));
        apps.push(a);
    }
    let left_out = value
        .get("left_out")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|l| serde_json::from_value::<LeftOut>(l.clone()).ok())
        .filter(|l| valid_app_name(&l.name) && !apps.iter().any(|a| a.name == l.name))
        .take(MAX_APPS)
        .map(|l| LeftOut {
            why: l.why.chars().take(200).collect(),
            ..l
        })
        .collect();
    let encrypted = value
        .get("encrypted")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Ok(Some(Reinstall {
        format: REINSTALL_FORMAT,
        created,
        time,
        encrypted,
        apps,
        left_out,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const SPEC: &str = r#"{"description":"An app","containers":[{"name":"web","image":"ghcr.io/example/app:1.0"}]}"#;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("melissa-reinstall-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn export(app: &str, spec: Option<&str>) -> String {
        let mut labels = BTreeMap::new();
        labels.insert(OWNER_AGENT_LABEL.to_string(), "ada-1".to_string());
        let mut annotations = BTreeMap::new();
        annotations.insert(INSTALLED_FOR_ANNOTATION.to_string(), "p1".to_string());
        serde_json::to_string(&AppExport {
            format: 1,
            app: app.into(),
            spec: spec.map(str::to_string),
            labels,
            annotations,
            replicas: 1,
            mode: "stop".into(),
            volumes: vec![],
            volumes_left_out: vec![],
            dump: None,
        })
        .unwrap()
    }

    #[test]
    fn an_entry_needs_a_checked_export_and_a_valid_spec() {
        let root = Path::new("/var/lib/rancher/k3s/storage");
        if AppSpec::from_text(SPEC).is_err() {
            // The fixture spec must be valid for the rest of the test to mean anything.
            panic!("fixture spec invalid: {:?}", AppSpec::from_text(SPEC).err());
        }
        let e = entry_of("notes", &export("notes", Some(SPEC)), root).unwrap();
        assert_eq!(e.agent.as_deref(), Some("ada-1"));
        assert_eq!(e.installed_for.as_deref(), Some("p1"));
        assert!(entry_of("notes", &export("photos", Some(SPEC)), root).is_err());
        assert!(entry_of("notes", &export("notes", None), root).is_err());
        assert!(entry_of("notes", &export("notes", Some("{\"containers\":42}")), root).is_err());
        assert!(entry_of("../x", &export("notes", Some(SPEC)), root).is_err());
        assert!(entry_of("notes", "{not json", root).is_err());
    }

    #[test]
    fn a_malicious_list_is_dropped_entry_by_entry() {
        let d = scratch("evil");
        let list = serde_json::json!({
            "format": 1, "created": 5, "time": 1000,
            "apps": [
                {"name": "notes", "spec": SPEC, "agent": "ada-1", "installed_for": "p1"},
                {"name": "notes", "spec": SPEC},
                {"name": "../../etc", "spec": SPEC},
                {"name": "bad", "spec": "{\"containers\": \"x\"}"},
                {"name": "odd", "spec": SPEC, "agent": "a b<script>", "installed_for": "../p"},
                {"name": 5},
            ],
            "left_out": [{"name": "<b>", "why": "x"}, {"name": "mail", "why": "no spec"}],
        });
        std::fs::write(d.join(REINSTALL_FILE), list.to_string()).unwrap();
        let r = load_reinstall(&d).unwrap().unwrap();
        let names: Vec<&str> = r.apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["notes", "odd"]);
        assert_eq!(r.apps[1].agent, None);
        assert_eq!(r.apps[1].installed_for, None);
        assert_eq!(r.left_out.len(), 1);
        assert_eq!(r.time, 1000);
        for text in [
            "{not json".to_string(),
            r#"{"format":2,"time":1,"apps":[]}"#.to_string(),
            r#"{"format":1,"time":0,"apps":[]}"#.to_string(),
            format!(r#"{{"format":1,"time":1,"pad":"{}"}}"#, "x".repeat(9 << 20)),
        ] {
            std::fs::write(d.join(REINSTALL_FILE), text).unwrap();
            assert!(load_reinstall(&d).is_err());
        }
        std::fs::remove_file(d.join(REINSTALL_FILE)).unwrap();
        assert_eq!(load_reinstall(&d).unwrap(), None);
    }

    #[test]
    fn a_saved_list_reads_back() {
        let d = scratch("save");
        let r = Reinstall {
            format: 0,
            created: 9,
            time: 1000,
            encrypted: true,
            apps: vec![ReinstallApp {
                name: "notes".into(),
                spec: SPEC.into(),
                agent: None,
                installed_for: Some("p1".into()),
            }],
            left_out: vec![LeftOut {
                name: "mail".into(),
                why: "no spec".into(),
            }],
        };
        save(&d, &r).unwrap();
        let back = load_reinstall(&d).unwrap().unwrap();
        assert_eq!(back.apps, r.apps);
        assert_eq!(back.format, REINSTALL_FORMAT);
    }
}
