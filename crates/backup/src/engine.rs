//! The backup engine: restic today ([`Restic`]), behind [`BackupEngine`] so rustic_core (same
//! repository format) can replace it.
//!
//! restic is a pinned static binary in the image (packaging/container/restic.lock), run with
//! `--json` and a cleared environment. Two options this relies on:
//! - `--insecure-no-password` (restic 0.17.0, 2024-07): an unencrypted-in-effect repository
//!   with an empty password, for owners who turn encryption off;
//! - `backup --stdin-from-command` (restic 0.17.0): restic runs the dump command itself, stores
//!   its standard output and fails the snapshot if the command exits non-zero.
//!
//! Exit codes used (restic 0.17.0+; 12 since 0.17.1): 3 = some source files unreadable,
//! 10 = no repository, 11 = locked, 12 = wrong password. Fatal errors end with an
//! `{"message_type": "exit_error"}` line on stderr.

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use jiff::{tz::TimeZone, Timestamp};
use serde::Deserialize;

use crate::{config::Retention, BackupError};

/// How to open one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub path: PathBuf,
    /// The recovery key's file; `None`: no password (`--insecure-no-password`).
    pub password_file: Option<PathBuf>,
}

/// One snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub id: String,
    /// Unix seconds (the run's time; every snapshot of a run has the same).
    pub time: i64,
    pub tags: Vec<String>,
    pub paths: Vec<String>,
    /// The size of what was backed up (restic's summary, 0.17+); 0 when unknown.
    pub bytes: u64,
}

impl Snapshot {
    pub fn has_tags(&self, tags: &[String]) -> bool {
        tags.iter().all(|t| self.tags.contains(t))
    }
}

/// The item a snapshot belongs to, for retention: its `item:` tag, or its `app:` and `part:`
/// tags, sorted; other tags (the release, the run's app count) left out so they never split
/// an item's history. `None` for anything that isn't one of Melissa's shapes (left alone).
pub fn item_key(tags: &[String]) -> Option<Vec<String>> {
    let mut key: Vec<String> = tags
        .iter()
        .filter(|t| t.starts_with("item:") || t.starts_with("app:") || t.starts_with("part:"))
        .cloned()
        .collect();
    key.sort();
    key.dedup();
    let ok = match key.as_slice() {
        [one] => one == "item:state" || one == "item:k3s",
        [app, part] => {
            app.strip_prefix("app:")
                .is_some_and(melissa_appspec::valid_app_name)
                && (part == "part:files" || part == "part:dump")
        }
        _ => false,
    };
    ok.then_some(key)
}

/// What a backup added.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Added {
    /// `None` when restic skipped the snapshot (nothing changed and `--skip-if-unchanged`).
    pub snapshot: Option<String>,
    pub bytes_added: u64,
    pub files: u64,
    /// Some source files could not be read (exit code 3); the snapshot exists without them.
    pub incomplete: bool,
}

/// One backup to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source<'a> {
    pub tags: &'a [String],
    /// The run's time (Unix seconds).
    pub time: i64,
}

pub trait BackupEngine {
    /// Make a new repository; returns its id.
    fn init(&self, repo: &Repo) -> Result<String, BackupError>;
    /// The id of an existing repository (also proves the key opens it).
    fn repo_id(&self, repo: &Repo) -> Result<String, BackupError>;
    /// Back up `paths` without `excludes`.
    fn backup_paths(
        &self,
        repo: &Repo,
        source: &Source<'_>,
        paths: &[PathBuf],
        excludes: &[PathBuf],
    ) -> Result<Added, BackupError>;
    /// Back up what `argv` prints, stored as `/<file>`; fails if it exits non-zero.
    fn backup_command(
        &self,
        repo: &Repo,
        source: &Source<'_>,
        file: &str,
        argv: &[String],
    ) -> Result<Added, BackupError>;
    /// Snapshots with every one of `tags`, oldest first.
    fn snapshots(&self, repo: &Repo, tags: &[String]) -> Result<Vec<Snapshot>, BackupError>;
    /// Restore a whole snapshot below `target` (paths keep their absolute form under it).
    fn restore(&self, repo: &Repo, snapshot: &str, target: &Path) -> Result<(), BackupError>;
    /// Feed file `/<file>` of a snapshot to `consumer`'s standard input and wait for both.
    fn dump_into(
        &self,
        repo: &Repo,
        snapshot: &str,
        file: &str,
        consumer: &mut Command,
    ) -> Result<(), BackupError>;
    /// Apply the retention policy to each item's snapshots ([`item_key`]) and prune.
    /// Returns how many snapshots went.
    fn forget(&self, repo: &Repo, retention: &Retention) -> Result<usize, BackupError>;
    /// One small file of a snapshot (`path` absolute, as it was backed up), at most `max`
    /// bytes, as text. `None`: the snapshot has no such file. Larger or not UTF-8: an error.
    fn read_file(
        &self,
        repo: &Repo,
        snapshot: &str,
        path: &Path,
        max: u64,
    ) -> Result<Option<String>, BackupError>;
}

/// restic as a child process.
#[derive(Debug, Clone)]
pub struct Restic {
    pub binary: PathBuf,
    /// `--host` of new snapshots and the forget filter.
    pub host: String,
}

impl Restic {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            host: crate::SNAPSHOT_HOST.into(),
        }
    }

    /// The image's restic.
    pub fn system() -> Self {
        Self::new(crate::RESTIC_BIN)
    }

    fn command(&self, repo: &Repo, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("TZ", "UTC")
            .arg("--repo")
            .arg(&repo.path)
            .args(["--no-cache", "--json", "--quiet"]);
        match &repo.password_file {
            Some(f) => {
                cmd.arg("--password-file").arg(f);
            }
            None => {
                cmd.arg("--insecure-no-password");
            }
        }
        cmd.args(args).stdin(Stdio::null());
        cmd
    }

    fn backup_command_line(&self, repo: &Repo, source: &Source<'_>) -> Command {
        let time = restic_time(source.time);
        let mut cmd = self.command(repo, &["backup", "--host", &self.host, "--time", &time]);
        for t in source.tags {
            cmd.arg("--tag").arg(t);
        }
        cmd
    }
}

/// `--time` for restic (UTC, as TZ is set for it).
fn restic_time(unix: i64) -> String {
    Timestamp::from_second(unix)
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .to_zoned(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Map a failed run to an error: restic's exit code and its `exit_error` message.
fn failure(code: Option<i32>, stderr: &str) -> BackupError {
    let message = stderr
        .lines()
        .rev()
        .find_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l.trim()).ok()?;
            (v["message_type"] == "exit_error")
                .then(|| v["message"].as_str().map(str::to_string))?
        })
        .unwrap_or_else(|| {
            let tail: Vec<&str> = stderr.lines().rev().take(3).collect();
            tail.into_iter().rev().collect::<Vec<_>>().join(" / ")
        });
    let message: String = message.chars().take(500).collect();
    match code {
        Some(10) => BackupError::NoRepository,
        Some(11) => BackupError::Locked,
        Some(12) => BackupError::WrongKey,
        _ => BackupError::Engine(format!(
            "{} (exit {})",
            if message.is_empty() {
                "failed"
            } else {
                &message
            },
            code.map_or("signal".to_string(), |c| c.to_string())
        )),
    }
}

/// Run to the end; stdout on success (exit 0, or 3 when `partial_ok`).
fn run(mut cmd: Command, partial_ok: bool) -> Result<(String, bool), BackupError> {
    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| BackupError::Engine(format!("cannot run restic: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    match out.status.code() {
        Some(0) => Ok((stdout, false)),
        Some(3) if partial_ok => Ok((stdout, true)),
        code => Err(failure(code, &stderr)),
    }
}

/// The `summary` line of `backup --json`.
fn parse_summary(stdout: &str, incomplete: bool) -> Result<Added, BackupError> {
    #[derive(Deserialize)]
    struct Summary {
        snapshot_id: Option<String>,
        #[serde(default)]
        data_added: u64,
        #[serde(default)]
        total_files_processed: u64,
    }
    let summary = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["message_type"] == "summary")
        .ok_or_else(|| BackupError::Engine("backup gave no summary".into()))?;
    let s: Summary =
        serde_json::from_value(summary).map_err(|e| BackupError::Engine(e.to_string()))?;
    Ok(Added {
        snapshot: s.snapshot_id,
        bytes_added: s.data_added,
        files: s.total_files_processed,
        incomplete,
    })
}

/// `snapshots --json`: a JSON array.
pub fn parse_snapshots(stdout: &str) -> Result<Vec<Snapshot>, BackupError> {
    #[derive(Deserialize)]
    struct RawSummary {
        #[serde(default)]
        total_bytes_processed: u64,
    }
    #[derive(Deserialize)]
    struct Raw {
        id: String,
        time: String,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        paths: Vec<String>,
        #[serde(default)]
        summary: Option<RawSummary>,
    }
    let raw: Vec<Raw> = serde_json::from_str(stdout.trim())
        .map_err(|e| BackupError::Engine(format!("snapshot list: {e}")))?;
    let mut out: Vec<Snapshot> = raw
        .into_iter()
        .map(|r| {
            let time = r
                .time
                .parse::<Timestamp>()
                .map(|t| t.as_second())
                .map_err(|e| BackupError::Engine(format!("snapshot time `{}`: {e}", r.time)))?;
            Ok(Snapshot {
                id: r.id,
                time,
                tags: r.tags,
                paths: r.paths,
                bytes: r.summary.map_or(0, |s| s.total_bytes_processed),
            })
        })
        .collect::<Result<_, BackupError>>()?;
    out.sort_by_key(|s| s.time);
    Ok(out)
}

/// How many snapshots a `forget --json` removed (its output is a JSON array of groups).
fn forgotten(stdout: &str) -> usize {
    stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|v| v.as_array().cloned())
        .map(|groups| {
            groups
                .iter()
                .map(|g| g["remove"].as_array().map_or(0, Vec::len))
                .sum()
        })
        .unwrap_or(0)
}

/// A snapshot id as restic prints them (hex).
fn snapshot_id(id: &str) -> Result<&str, BackupError> {
    if !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(id)
    } else {
        Err(BackupError::Invalid(format!("`{id}` is not a snapshot id")))
    }
}

impl BackupEngine for Restic {
    fn init(&self, repo: &Repo) -> Result<String, BackupError> {
        let (out, _) = run(self.command(repo, &["init"]), false)?;
        out.lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find(|v| v["message_type"] == "initialized")
            .and_then(|v| v["id"].as_str().map(str::to_string))
            .ok_or_else(|| BackupError::Engine("init gave no repository id".into()))
    }

    fn repo_id(&self, repo: &Repo) -> Result<String, BackupError> {
        // Read only: no lock file on the drive (adopting a drive never writes to it).
        let (out, _) = run(self.command(repo, &["--no-lock", "cat", "config"]), false)?;
        let v: serde_json::Value = serde_json::from_str(out.trim())
            .map_err(|e| BackupError::Engine(format!("repository config: {e}")))?;
        v["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| BackupError::Engine("the repository has no id".into()))
    }

    fn backup_paths(
        &self,
        repo: &Repo,
        source: &Source<'_>,
        paths: &[PathBuf],
        excludes: &[PathBuf],
    ) -> Result<Added, BackupError> {
        if paths.is_empty() {
            return Err(BackupError::Invalid("nothing to back up".into()));
        }
        let mut cmd = self.backup_command_line(repo, source);
        for e in excludes {
            cmd.arg("--exclude").arg(e);
        }
        cmd.arg("--").args(paths);
        let (out, incomplete) = run(cmd, true)?;
        parse_summary(&out, incomplete)
    }

    fn backup_command(
        &self,
        repo: &Repo,
        source: &Source<'_>,
        file: &str,
        argv: &[String],
    ) -> Result<Added, BackupError> {
        if argv.is_empty() || !melissa_appspec::backup::file_name(file) {
            return Err(BackupError::Invalid("bad dump command or file name".into()));
        }
        let mut cmd = self.backup_command_line(repo, source);
        cmd.args(["--stdin-filename", file, "--stdin-from-command", "--"])
            .args(argv);
        let (out, _) = run(cmd, false)?;
        parse_summary(&out, false)
    }

    fn snapshots(&self, repo: &Repo, tags: &[String]) -> Result<Vec<Snapshot>, BackupError> {
        // Read only (see repo_id); runs are one at a time anyway (Device::lock).
        let mut cmd = self.command(repo, &["--no-lock", "snapshots", "--host", &self.host]);
        if !tags.is_empty() {
            cmd.arg("--tag").arg(tags.join(","));
        }
        let (out, _) = run(cmd, false)?;
        parse_snapshots(&out)
    }

    fn restore(&self, repo: &Repo, snapshot: &str, target: &Path) -> Result<(), BackupError> {
        let mut cmd = self.command(repo, &["restore", snapshot_id(snapshot)?, "--target"]);
        cmd.arg(target);
        run(cmd, false).map(|_| ())
    }

    fn dump_into(
        &self,
        repo: &Repo,
        snapshot: &str,
        file: &str,
        consumer: &mut Command,
    ) -> Result<(), BackupError> {
        if !melissa_appspec::backup::file_name(file) {
            return Err(BackupError::Invalid(format!("bad file name `{file}`")));
        }
        let path = format!("/{file}");
        let mut dump = self
            .command(repo, &["dump", snapshot_id(snapshot)?, &path])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| BackupError::Engine(format!("cannot run restic: {e}")))?;
        let Some(pipe) = dump.stdout.take() else {
            let _ = dump.kill();
            return Err(BackupError::Engine(
                "no output pipe from restic dump".into(),
            ));
        };
        let consumer_status = consumer
            .stdin(Stdio::from(pipe))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        let mut stderr = String::new();
        if let Some(mut e) = dump.stderr.take() {
            let _ = e.read_to_string(&mut stderr);
        }
        let dump_status = dump
            .wait()
            .map_err(|e| BackupError::Engine(format!("waiting for restic: {e}")))?;
        let consumer = consumer_status
            .map_err(|e| BackupError::Failed(format!("cannot run the restore command: {e}")))?;
        if !dump_status.success() {
            return Err(failure(dump_status.code(), &stderr));
        }
        if !consumer.status.success() {
            let err = String::from_utf8_lossy(&consumer.stderr);
            let tail: String = err
                .chars()
                .rev()
                .take(300)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            return Err(BackupError::Failed(format!(
                "the restore command failed ({}): {}",
                consumer.status,
                tail.trim()
            )));
        }
        Ok(())
    }

    fn forget(&self, repo: &Repo, retention: &Retention) -> Result<usize, BackupError> {
        retention.validate()?;
        // One forget per item (not `--group-by host,tags`: the release tag would start a new
        // group with every update, and old groups would never shrink), then one prune.
        let items: std::collections::BTreeSet<Vec<String>> = self
            .snapshots(repo, &[])?
            .iter()
            .filter_map(|s| item_key(&s.tags))
            .collect();
        let mut removed = 0;
        for key in items {
            let tags = key.join(",");
            let mut cmd = self.command(
                repo,
                &[
                    "forget",
                    "--host",
                    &self.host,
                    "--tag",
                    &tags,
                    "--group-by",
                    "host",
                ],
            );
            cmd.args(retention.forget_args());
            let (out, _) = run(cmd, false)?;
            removed += forgotten(&out);
        }
        if removed > 0 {
            run(self.command(repo, &["prune"]), false)?;
        }
        Ok(removed)
    }

    fn read_file(
        &self,
        repo: &Repo,
        snapshot: &str,
        path: &Path,
        max: u64,
    ) -> Result<Option<String>, BackupError> {
        let Some(p) = path.to_str().filter(|p| p.starts_with('/')) else {
            return Err(BackupError::Invalid(format!(
                "not a plain absolute path: {}",
                path.display()
            )));
        };
        let mut dump = self
            .command(repo, &["dump", snapshot_id(snapshot)?, p])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| BackupError::Engine(format!("cannot run restic: {e}")))?;
        let mut bytes = Vec::new();
        if let Some(out) = dump.stdout.take() {
            // One byte more than allowed tells a file that is too large.
            out.take(max.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|e| BackupError::Engine(format!("reading restic's output: {e}")))?;
        }
        if bytes.len() as u64 > max {
            let _ = dump.kill();
            let _ = dump.wait();
            return Err(BackupError::Invalid(format!(
                "{p} in the backup is larger than {max} bytes"
            )));
        }
        let mut stderr = String::new();
        if let Some(mut e) = dump.stderr.take() {
            let _ = e.read_to_string(&mut stderr);
        }
        let status = dump
            .wait()
            .map_err(|e| BackupError::Engine(format!("waiting for restic: {e}")))?;
        if !status.success() {
            if stderr.contains("not found") {
                return Ok(None);
            }
            return Err(failure(status.code(), &stderr));
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| BackupError::Invalid(format!("{p} in the backup is not text")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_utc_seconds() {
        assert_eq!(restic_time(0), "1970-01-01 00:00:00");
        assert_eq!(restic_time(1_795_835_400), "2026-11-28 03:10:00");
    }

    #[test]
    fn errors_map_restic_exit_codes() {
        let stderr =
            "something\n{\"message_type\":\"exit_error\",\"code\":1,\"message\":\"Fatal: boom\"}\n";
        assert!(matches!(
            failure(Some(10), stderr),
            BackupError::NoRepository
        ));
        assert!(matches!(failure(Some(11), stderr), BackupError::Locked));
        assert!(matches!(failure(Some(12), stderr), BackupError::WrongKey));
        let e = failure(Some(1), stderr).to_string();
        assert!(e.contains("Fatal: boom") && e.contains("exit 1"), "{e}");
        let e = failure(None, "plain text\n").to_string();
        assert!(e.contains("plain text") && e.contains("signal"), "{e}");
    }

    #[test]
    fn summaries_and_snapshot_lists_parse() {
        let out = "{\"message_type\":\"status\"}\n{\"message_type\":\"summary\",\"data_added\":42,\"total_files_processed\":3,\"snapshot_id\":\"abcd\"}\n";
        let a = parse_summary(out, false).unwrap();
        assert_eq!(a.snapshot.as_deref(), Some("abcd"));
        assert_eq!((a.bytes_added, a.files), (42, 3));
        assert!(parse_summary("{}", false).is_err());

        let list = r#"[{"time":"2026-11-29T03:00:00Z","id":"bb","tags":["app:a","part:files"],"paths":["/x"],
                        "summary":{"total_bytes_processed":4096,"data_added":12}},
                      {"time":"2026-11-22T03:00:00.000000001+00:00","id":"aa"}]"#;
        let s = parse_snapshots(list).unwrap();
        assert_eq!(s[0].id, "aa");
        assert_eq!((s[0].bytes, s[1].bytes), (0, 4096));
        assert_eq!(s[1].time, 1_795_921_200);
        assert!(s[1].has_tags(&["app:a".into()]));
        assert!(!s[0].has_tags(&["app:a".into()]));
    }

    #[test]
    fn retention_groups_by_item_only() {
        let t = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(
            item_key(&t(&[
                "melissa-version:0.4.0",
                "item:state",
                "melissa-apps:3"
            ])),
            Some(t(&["item:state"]))
        );
        assert_eq!(
            item_key(&t(&["part:files", "melissa-version:0.5.0", "app:notes"])),
            Some(t(&["app:notes", "part:files"]))
        );
        for odd in [
            &["app:notes"][..],
            &["item:other"],
            &["app:../x", "part:files"],
            &["app:a", "part:files", "item:state"],
            &["app:a", "part:other"],
            &[],
        ] {
            assert_eq!(item_key(&t(odd)), None, "{odd:?}");
        }
        assert_eq!(forgotten(r#"[{"remove":[{},{}]},{"remove":null},{}]"#), 2);
        assert_eq!(forgotten("nothing"), 0);
    }

    #[test]
    fn snapshot_ids_are_checked_before_they_reach_restic() {
        assert!(snapshot_id("abc123").is_ok());
        assert!(snapshot_id("--target=/").is_err());
        assert!(snapshot_id("").is_err());
    }
}
