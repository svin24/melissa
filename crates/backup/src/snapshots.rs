//! What the drive holds, for the server: `snapshots.json` in [`crate::STATUS_DIR`] (root writes
//! it, 0640 root:melissa, like `status.json`), one entry per backup run, newest first.
//!
//! Root writes it for the `list` request, after every backup run (retention included), and
//! after a drive was adopted. The server reads it with [`load_snapshots`], which trusts
//! nothing: the file is size-capped, a newer format is refused, and every run that fails a
//! check (a bad app name, a time not after 1970, too many apps) is dropped, not used.
//!
//! A run is every snapshot with the same time (`--time`, the run's start): that time is what
//! `restore-<app>@<t>` and `restore-all@<t>` take. Each snapshot of a run made by this version
//! carries two more tags: [`VERSION_TAG`] (the Melissa release that made it) and [`APPS_TAG`]
//! (how many apps the run meant to back up, so a run that lost an app is not "complete").
//! Retention groups snapshots by their item only (`engine::item_key`), so these tags never
//! split an item's history.

use std::{cmp::Ordering, collections::BTreeMap, path::Path};

use melissa_appspec::valid_app_name;
use serde::{Deserialize, Serialize};

use crate::{
    engine::Snapshot,
    fsutil,
    run::{DUMP_TAG, FILES_TAG, STATE_TAG},
    BackupError,
};

pub const SNAPSHOTS_FILE: &str = "snapshots.json";
pub const SNAPSHOTS_FORMAT: u32 = 1;
/// Largest `snapshots.json` the server reads.
pub const MAX_SNAPSHOTS_BYTES: u64 = 4 * 1024 * 1024;
/// Most runs listed (newest first) and apps per run.
pub const MAX_RUNS: usize = 1000;
pub const MAX_APPS_PER_RUN: usize = 256;
/// `melissa-version:<release>` on every snapshot of a run.
pub const VERSION_TAG: &str = "melissa-version:";
/// `melissa-apps:<n>`: the number of apps the run meant to back up.
pub const APPS_TAG: &str = "melissa-apps:";
const MAX_VERSION_LEN: usize = 64;

/// `snapshots.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshots {
    pub format: u32,
    /// Unix seconds when root listed the drive.
    pub updated: i64,
    /// The repository listed (the server ignores a list of another repository than the one
    /// set up now).
    #[serde(default)]
    pub repo_id: Option<String>,
    /// Newest first.
    pub runs: Vec<RunInfo>,
}

/// One backup run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfo {
    /// Unix seconds: what `restore-<app>@<t>` and `restore-all@<t>` take.
    pub time: i64,
    /// The release that made it; `None` for runs before it was recorded.
    #[serde(default)]
    pub melissa_version: Option<String>,
    /// Melissa's state and every app of the run are there.
    #[serde(default)]
    pub complete: bool,
    /// A copy of Melissa's settings and data (`item:state`) is there.
    #[serde(default)]
    pub state: bool,
    /// The apps that can be restored from this run (their files are there).
    #[serde(default)]
    pub apps: Vec<RunApp>,
    /// All the run's snapshots together (bytes of the files backed up; 0 if unknown).
    #[serde(default)]
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunApp {
    pub name: String,
    /// Its files and dump (0 if unknown).
    #[serde(default)]
    pub bytes: u64,
}

/// A release string as it may go into a tag: letters, digits and `.`, `_`, `+`, `-`; at most
/// 64. (restic separates tags by commas; nothing else odd reaches its argv.)
pub fn valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= MAX_VERSION_LEN
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// The version tag for release `v`, if `v` may be one.
pub fn version_tag(v: &str) -> Option<String> {
    valid_version(v).then(|| format!("{VERSION_TAG}{v}"))
}

/// Compare two releases: Melissa's versions (`26.12.0`, `26.12.0-beta.2`,
/// `26.12.1-edge.1532+g9e2b5f1`, `0.0.0-dev`) by their SemVer precedence
/// ([`melissa_version::Version`]), so a later edge build of the same base is newer. Anything
/// else (`v0.4`, `0.3.1-rc1`) by the numbers before any `-`/`+`. `None` when either is neither
/// (a revision hash, say).
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let release = |v: &str| {
        v.strip_prefix(['v', 'V'])
            .unwrap_or(v)
            .parse::<melissa_version::Version>()
    };
    if let (Ok(x), Ok(y)) = (release(a), release(b)) {
        return Some(x.cmp(&y));
    }
    fn parts(v: &str) -> Option<Vec<u64>> {
        let v = v.strip_prefix(['v', 'V']).unwrap_or(v);
        let core = v.split(['-', '+']).next()?;
        let parts: Vec<u64> = core
            .split('.')
            .map(|p| {
                (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| p.parse().ok())
                    .flatten()
            })
            .collect::<Option<_>>()?;
        (1..=4).contains(&parts.len()).then_some(parts)
    }
    let (mut a, mut b) = (parts(a)?, parts(b)?);
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    Some(a.cmp(&b))
}

fn tag_value<'a>(tags: &'a [String], prefix: &str) -> Option<&'a str> {
    tags.iter().find_map(|t| t.strip_prefix(prefix))
}

/// Group `snapshots` into runs, newest first (at most [`MAX_RUNS`]).
pub fn runs_of(snapshots: &[Snapshot]) -> Vec<RunInfo> {
    let mut by_time: BTreeMap<i64, Vec<&Snapshot>> = BTreeMap::new();
    for s in snapshots.iter().filter(|s| s.time > 0) {
        by_time.entry(s.time).or_default().push(s);
    }
    by_time
        .into_iter()
        .rev()
        .take(MAX_RUNS)
        .map(|(time, snaps)| run_of(time, &snaps))
        .collect()
}

fn run_of(time: i64, snaps: &[&Snapshot]) -> RunInfo {
    let state = snaps.iter().any(|s| s.tags.iter().any(|t| t == STATE_TAG));
    let melissa_version = snaps
        .iter()
        .filter_map(|s| tag_value(&s.tags, VERSION_TAG))
        .find(|v| valid_version(v))
        .map(str::to_string);
    let expected: Option<usize> = snaps
        .iter()
        .filter_map(|s| tag_value(&s.tags, APPS_TAG))
        .find_map(|n| n.parse().ok());
    // Per app: its files part is there, and the bytes of its parts.
    let mut apps: BTreeMap<&str, (bool, u64)> = BTreeMap::new();
    for s in snaps {
        let Some(app) = tag_value(&s.tags, "app:").filter(|a| valid_app_name(a)) else {
            continue;
        };
        let e = apps.entry(app).or_default();
        if s.tags.iter().any(|t| t == FILES_TAG) {
            e.0 = true;
        } else if !s.tags.iter().any(|t| t == DUMP_TAG) {
            continue;
        }
        e.1 = e.1.saturating_add(s.bytes);
    }
    let restorable: Vec<RunApp> = apps
        .iter()
        .filter(|(_, (files, _))| *files)
        .take(MAX_APPS_PER_RUN)
        .map(|(name, (_, bytes))| RunApp {
            name: (*name).to_string(),
            bytes: *bytes,
        })
        .collect();
    let all_there =
        apps.values().all(|(files, _)| *files) && expected.is_none_or(|n| n == restorable.len());
    RunInfo {
        time,
        melissa_version,
        complete: state && all_there,
        state,
        apps: restorable,
        bytes: snaps.iter().fold(0u64, |a, s| a.saturating_add(s.bytes)),
    }
}

/// Write `snapshots.json` into `dir` atomically, readable by the directory's group.
pub fn save(dir: &Path, snapshots: &Snapshots) -> Result<(), BackupError> {
    let mut s = snapshots.clone();
    s.format = SNAPSHOTS_FORMAT;
    let text = serde_json::to_vec_pretty(&s).map_err(|e| BackupError::Failed(e.to_string()))?;
    fsutil::write_atomic(&dir.join(SNAPSHOTS_FILE), &text, 0o640, true)
}

/// Read `snapshots.json` in `dir` (the server's side); `None` when root hasn't written one.
/// Too large, not JSON, or a format this version doesn't know: an error. Runs that fail a
/// check are dropped: a time not after 1970, a bad release string, an app name that isn't
/// one, a repeated app or time, too many apps. At most [`MAX_RUNS`], newest first.
pub fn load_snapshots(dir: &Path) -> Result<Option<Snapshots>, BackupError> {
    let Some(text) = fsutil::read_small(&dir.join(SNAPSHOTS_FILE), MAX_SNAPSHOTS_BYTES)? else {
        return Ok(None);
    };
    let bad = |why: &str| BackupError::Invalid(format!("backup list: {why}"));
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| bad("not readable"))?;
    let format = value
        .get("format")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| bad("no format"))?;
    if format != u64::from(SNAPSHOTS_FORMAT) {
        return Err(bad(&format!(
            "format {format}, this Melissa reads {SNAPSHOTS_FORMAT}"
        )));
    }
    let updated = value
        .get("updated")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let raw = value
        .get("runs")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| bad("no runs"))?;
    let mut runs: Vec<RunInfo> = Vec::new();
    for r in raw {
        let Ok(run) = serde_json::from_value::<RunInfo>(r.clone()) else {
            continue;
        };
        if run_ok(&run) && !runs.iter().any(|o| o.time == run.time) {
            runs.push(run);
        }
    }
    runs.sort_by_key(|r| std::cmp::Reverse(r.time));
    runs.truncate(MAX_RUNS);
    let repo_id = value
        .get("repo_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
        .map(str::to_string);
    Ok(Some(Snapshots {
        format: SNAPSHOTS_FORMAT,
        updated,
        repo_id,
        runs,
    }))
}

/// The run a whole-device restore takes when no backup is chosen ("the latest"): the newest
/// with Melissa's state. One rule for the server's page and root.
pub fn latest_whole(runs: &[RunInfo]) -> Option<&RunInfo> {
    runs.iter().find(|r| r.state)
}

/// The run an app's restore takes when no backup is chosen: the newest that holds the app.
pub fn latest_with_app<'a>(runs: &'a [RunInfo], app: &str) -> Option<&'a RunInfo> {
    runs.iter().find(|r| r.apps.iter().any(|a| a.name == app))
}

fn run_ok(r: &RunInfo) -> bool {
    r.time > 0
        && r.melissa_version.as_deref().is_none_or(valid_version)
        && r.apps.len() <= MAX_APPS_PER_RUN
        && r.apps
            .iter()
            .enumerate()
            .all(|(i, a)| valid_app_name(&a.name) && !r.apps[..i].iter().any(|o| o.name == a.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch;

    fn snap(time: i64, tags: &[&str], bytes: u64) -> Snapshot {
        Snapshot {
            id: "ab".into(),
            time,
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            paths: vec![],
            bytes,
        }
    }

    #[test]
    fn runs_group_by_time_newest_first() {
        let v = "melissa-version:0.4.0";
        let snaps = vec![
            // An old run without the tags: complete when every app it has is there.
            snap(100, &["item:state"], 10),
            snap(100, &["app:notes", "part:files"], 5),
            // A run that lost an app (two meant, one there).
            snap(200, &["item:state", v, "melissa-apps:2"], 10),
            snap(200, &["item:k3s", v, "melissa-apps:2"], 7),
            snap(200, &["app:notes", "part:files", v, "melissa-apps:2"], 5),
            snap(200, &["app:notes", "part:dump", v, "melissa-apps:2"], 3),
            // Only an app's dump, and a bad app name: neither is restorable.
            snap(300, &["app:wiki", "part:dump"], 1),
            snap(300, &["app:../etc", "part:files"], 1),
            snap(-5, &["item:state"], 1),
        ];
        let runs = runs_of(&snaps);
        assert_eq!(
            runs.iter().map(|r| r.time).collect::<Vec<_>>(),
            [300, 200, 100]
        );
        let r300 = &runs[0];
        assert!(!r300.state && !r300.complete && r300.apps.is_empty());
        let r200 = &runs[1];
        assert_eq!(r200.melissa_version.as_deref(), Some("0.4.0"));
        assert!(r200.state && !r200.complete);
        assert_eq!(
            r200.apps,
            [RunApp {
                name: "notes".into(),
                bytes: 8
            }]
        );
        assert_eq!(r200.bytes, 25);
        let r100 = &runs[2];
        assert!(r100.complete && r100.melissa_version.is_none());
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert_eq!(compare_versions("0.10.0", "0.9.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("v1.2", "1.2.0"), Some(Ordering::Equal));
        assert_eq!(
            compare_versions("0.3.1-rc1", "0.3.1"),
            Some(Ordering::Equal)
        );
        assert_eq!(compare_versions("0.3.0", "0.3.1"), Some(Ordering::Less));
        assert_eq!(compare_versions("abc123", "0.3.1"), None);
        assert_eq!(compare_versions("1..2", "1"), None);
        // Melissa's releases (YY.MM.N): SemVer precedence, so edge builds of one base order.
        let newer = |a: &str, b: &str| compare_versions(a, b) == Some(Ordering::Greater);
        assert!(newer(
            "26.12.1-edge.20+gabc1234",
            "26.12.1-edge.10+gdef5678"
        ));
        assert!(newer("26.12.1", "26.12.1-edge.20+gabc1234"));
        assert!(newer("26.12.0", "26.12.0-beta.2"));
        assert!(newer("27.01.0", "26.12.9"));
        assert!(newer("26.12.0", melissa_version::DEV));
        assert_eq!(
            compare_versions("26.12.0-beta.2", "26.12.0-beta.2"),
            Some(Ordering::Equal)
        );
        assert!(valid_version("0.3.1+abc.1") && !valid_version("0.3,1") && !valid_version(""));
        assert_eq!(version_tag("a b"), None);
    }

    #[test]
    fn the_list_round_trips() {
        let d = scratch("snapshots");
        assert_eq!(load_snapshots(&d).unwrap(), None);
        let mut s = Snapshots {
            format: SNAPSHOTS_FORMAT,
            updated: 5,
            repo_id: Some("abc123".into()),
            runs: runs_of(&[
                snap(100, &["item:state"], 1),
                snap(200, &["app:notes", "part:files"], 2),
            ]),
        };
        save(&d, &s).unwrap();
        assert_eq!(load_snapshots(&d).unwrap(), Some(s.clone()));
        // One rule for "the latest": the newest with the state, or with the app.
        assert_eq!(latest_whole(&s.runs).map(|r| r.time), Some(100));
        assert_eq!(latest_with_app(&s.runs, "notes").map(|r| r.time), Some(200));
        assert_eq!(latest_with_app(&s.runs, "wiki"), None);
        // A repository id that isn't one is dropped.
        s.repo_id = Some("../x".into());
        save(&d, &s).unwrap();
        assert_eq!(load_snapshots(&d).unwrap().unwrap().repo_id, None);
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            d.join(SNAPSHOTS_FILE).metadata().unwrap().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn a_malicious_list_is_refused_or_its_bad_runs_dropped() {
        let d = scratch("snapshots-evil");
        let path = d.join(SNAPSHOTS_FILE);
        // Too large, not JSON, a newer or missing format: refused whole.
        let huge = vec![b' '; usize::try_from(MAX_SNAPSHOTS_BYTES).unwrap() + 1];
        std::fs::write(&path, huge).unwrap();
        assert!(load_snapshots(&d).is_err());
        for text in [
            "not json",
            r#"{"format": 2, "updated": 1, "runs": []}"#,
            r#"{"updated": 1, "runs": []}"#,
            r#"{"format": 1, "runs": {"time": 5}}"#,
            r#"[1, 2]"#,
        ] {
            std::fs::write(&path, text).unwrap();
            assert!(load_snapshots(&d).is_err(), "{text}");
        }
        // Bad runs go, good ones (also with fields this version doesn't know) stay.
        let many: Vec<serde_json::Value> = (0..MAX_APPS_PER_RUN + 1)
            .map(|i| serde_json::json!({"name": format!("a{i}"), "bytes": 1}))
            .collect();
        let text = serde_json::json!({"format": 1, "updated": 9, "surprise": true, "runs": [
            {"time": 100, "complete": true, "state": true, "apps": [{"name": "notes", "bytes": 3}],
             "bytes": 3, "melissa_version": "0.4.0", "extra": {"nested": [1]}},
            {"time": -1, "state": true},
            {"time": 0},
            {"time": 200, "apps": [{"name": "../etc", "bytes": 1}]},
            {"time": 201, "apps": [{"name": "Notes"}]},
            {"time": 202, "apps": [{"name": "a"}, {"name": "a"}]},
            {"time": 203, "apps": many},
            {"time": 204, "melissa_version": "1.0; rm -rf /"},
            {"time": 205, "bytes": -4},
            {"time": "300"},
            {"time": 9e300},
            {"time": 100, "state": false},
            "junk",
            null,
            {"time": 50},
        ]});
        std::fs::write(&path, text.to_string()).unwrap();
        let s = load_snapshots(&d).unwrap().unwrap();
        assert_eq!(s.updated, 9);
        assert_eq!(s.runs.iter().map(|r| r.time).collect::<Vec<_>>(), [100, 50]);
        assert!(s.runs[0].state, "the first of two runs with one time wins");
        assert_eq!(s.runs[0].apps[0].name, "notes");
        // An absurd number of runs is cut to the cap.
        let runs: Vec<serde_json::Value> = (1..=MAX_RUNS as i64 + 50)
            .map(|t| serde_json::json!({"time": t}))
            .collect();
        std::fs::write(
            &path,
            serde_json::json!({"format": 1, "updated": 1, "runs": runs}).to_string(),
        )
        .unwrap();
        let s = load_snapshots(&d).unwrap().unwrap();
        assert_eq!(s.runs.len(), MAX_RUNS);
        assert_eq!(s.runs[0].time, MAX_RUNS as i64 + 50);
    }
}
