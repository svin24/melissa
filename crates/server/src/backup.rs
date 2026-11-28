//! `melissa-server backup ...`: the root side of backups (`melissa_backup`,
//! docs/design/BACKUPS-2026-11-28.md). Root only; the server itself never runs any of this
//! (it leaves requests and reads the status).
//!
//! - `unit`: what `melissa-backup.service` runs (started by its path unit when a request
//!   arrives, and hourly by its timer): handle the requests, then the scheduled backup if due.
//! - `status`: print the status JSON.
//! - `now`: back up now and print the report.
//! - `setup <dir> [--no-encryption]`: by hand, set up a drive (root may pick any mounted
//!   drive's mount point; the server only below `/run/melissa-backup`). Prints the recovery
//!   key once.
//! - `adopt <dir>`: use the backups already on a drive (the key is read from stdin when they
//!   are encrypted).
//! - `snapshots`: list what the drive holds.
//! - `list`: write the runs on the drive to `snapshots.json` (what the page shows) and print it.
//! - `restore-app <app> [<unix time>]`: restore one app (latest, or that run).
//! - `restore-all [<unix time>] [--unencrypted]`: restore the whole device (latest, or that
//!   run): stops Melissa, puts her state back, starts a fresh cluster, restores the apps that
//!   are deployed. From backups that aren't encrypted it needs `--unencrypted` (anyone who had
//!   the drive could have changed them), and the device keeps its own people, passwords,
//!   sessions and provider settings.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use melissa_backup::{
    apps::Kubectl,
    config::Config,
    engine::Restic,
    k3s,
    key::RecoveryKey,
    run::Device,
    snapshots::valid_version,
    status::{self, Status},
};
use melissa_settings::{factory_reset::SystemHost, updates};

const USAGE: &str = "usage: melissa-server backup unit | status | now | setup <dir> \
                     [--no-encryption] | adopt <dir> | snapshots | list | restore-app <app> \
                     [<time>] | restore-all [<time>] [--unencrypted]";

/// The running release as the Updates page shows it (the image's release file, else
/// `MELISSA_VERSION`, else this build), if it may go into a snapshot tag.
fn running_release() -> Option<String> {
    let v = updates::Release::read(&updates::release_file()).version;
    valid_version(&v).then_some(v)
}

/// `<unix time>` of a restore (see `snapshots` or `list`).
fn unix_time(t: &str) -> anyhow::Result<i64> {
    t.parse::<i64>()
        .ok()
        .filter(|t| *t > 0)
        .context("the time is a Unix time (see `list`)")
}

/// What Needs attention needs from the backups' status (the server reads it; root writes
/// it). None where backups aren't on this install or the status can't be read.
pub fn attention_facts() -> Option<melissa_web::BackupFacts> {
    let dir = Path::new(melissa_backup::STATUS_DIR);
    if !dir.is_dir() {
        return None;
    }
    match Status::load(dir) {
        Ok(s) => Some(facts_of(&s)),
        Err(e) => {
            tracing::warn!("backup status for Needs attention: {e}");
            None
        }
    }
}

fn facts_of(s: &Status) -> melissa_web::BackupFacts {
    let secs = |t: i64| u64::try_from(t).unwrap_or(0);
    let apps = |r: &melissa_backup::status::Report, ok: bool| {
        r.items
            .iter()
            .filter(|i| i.ok == ok)
            .filter_map(|i| i.item.strip_prefix("app:").map(str::to_string))
            .collect::<Vec<_>>()
    };
    melissa_web::BackupFacts {
        configured: s.ready,
        running: s.running.is_some(),
        last_run: s.last_backup.as_ref().map(|r| melissa_web::BackupRun {
            started: secs(r.started),
            finished: secs(r.finished),
            ok: r.ok,
            whole: r.error.is_some(),
            failed_apps: apps(r, false),
            ok_apps: apps(r, true).len(),
        }),
        last_ok: s.last_ok.map(secs),
        waiting_for_drive: s.waiting_for_drive.is_some(),
        key_pending: s.recovery_key_pending,
    }
}

fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

pub fn command(args: &[String]) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .init();
    if args.first().is_some_and(|a| a == "status") {
        // The status directory is readable by the melissa group too.
        let s = Status::load(Path::new(melissa_backup::STATUS_DIR))?;
        println!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(());
    }
    if !is_root() {
        bail!("backups run as root inside the container: podman exec melissa melissa-server backup ...");
    }
    let engine = Restic::system();
    let cluster = Kubectl::system();
    let host = SystemHost::from_env();
    let mut device = Device::new("/", &engine);
    // (A whole-device restore starts a fresh cluster; k3s writes this file again when it
    // starts, and Kubectl reads it at each call.)
    if Path::new(melissa_backup::ADMIN_KUBECONFIG).is_file() {
        device.cluster = Some(&cluster);
    }
    device.host = Some(&host);
    device.melissa_version = running_release();
    device.k3s_version = std::fs::read_to_string(k3s::K3S_LOCK)
        .ok()
        .and_then(|t| k3s::lock_version(&t));
    match args {
        [c] if c == "unit" => {
            device.unit(&jiff::Zoned::now())?;
            Ok(())
        }
        [c] if c == "now" => {
            let _lock = device.begin()?;
            let report = device.backup("host");
            println!("{}", serde_json::to_string_pretty(&report)?);
            let ok = report.ok;
            device.record_backup(report).ok();
            if !ok {
                bail!("the backup did not finish cleanly");
            }
            Ok(())
        }
        [c, dir, rest @ ..] if c == "setup" => {
            let encrypted = match rest {
                [] => true,
                [f] if f == "--no-encryption" => false,
                _ => bail!(USAGE),
            };
            let _lock = device.begin()?;
            let mut config = device.config()?;
            config.target = Some(target(dir)?);
            config.encrypted = encrypted;
            config.repo_id = None;
            config.save(&device.config_dir())?;
            match device.init(&mut config)? {
                Some(key) => {
                    // Shown here; the server's copy is withdrawn (root saw it on the console).
                    status::withdraw_key(&device.status_dir()).ok();
                    println!(
                        "Backups set up at {dir}. Your recovery key (write it down; \
                              without it the backups can't be read on another device):\n\n  {}\n",
                        key.expose()
                    );
                }
                None => println!("Backups set up at {dir}, without encryption."),
            }
            device.update_status(|s| s.problem = None)?;
            Ok(())
        }
        [c, dir] if c == "adopt" => {
            let _lock = device.begin()?;
            let mut config = Config {
                target: Some(target(dir)?),
                ..device.config()?
            };
            let marker =
                melissa_backup::marker::read(&target(dir)?)?.context("no Melissa backups there")?;
            let key = if marker.encrypted {
                eprintln!("Recovery key:");
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                Some(RecoveryKey::parse(&line)?)
            } else {
                None
            };
            device.adopt(&mut config, key)?;
            device.update_status(|s| s.problem = None)?;
            println!("Using the backups at {dir}.");
            Ok(())
        }
        [c] if c == "snapshots" => {
            for s in device.snapshots()? {
                println!(
                    "{}  {}  {}",
                    s.time,
                    &s.id[..s.id.len().min(8)],
                    s.tags.join(",")
                );
            }
            Ok(())
        }
        [c] if c == "list" => {
            let _lock = device.begin()?;
            let list = device.list()?;
            println!("{}", serde_json::to_string_pretty(&list)?);
            Ok(())
        }
        [c, app, rest @ ..] if c == "restore-app" => {
            let at = match rest {
                [] => None,
                [t] => Some(unix_time(t)?),
                _ => bail!(USAGE),
            };
            let _lock = device.begin()?;
            let report = device.restore_app(app, at, "host");
            println!("{}", serde_json::to_string_pretty(&report)?);
            let ok = report.ok;
            device.record_restore(report).ok();
            if !ok {
                bail!("the restore did not finish cleanly");
            }
            Ok(())
        }
        [c, rest @ ..] if c == "restore-all" => {
            let plain_ok = rest.iter().any(|a| a == "--unencrypted");
            let rest: Vec<&String> = rest.iter().filter(|a| *a != "--unencrypted").collect();
            let at = match rest.as_slice() {
                [] => None,
                [t] => Some(unix_time(t)?),
                _ => bail!(USAGE),
            };
            let _lock = device.begin()?;
            let report = device.restore_all(at, plain_ok, "host");
            println!("{}", serde_json::to_string_pretty(&report)?);
            let ok = report.ok;
            device.record_restore(report).ok();
            if !ok {
                bail!("the restore did not finish cleanly (see the report)");
            }
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

fn target(dir: &str) -> anyhow::Result<PathBuf> {
    let p = PathBuf::from(dir);
    if !melissa_backup::config::plain_absolute(&p) {
        bail!("{dir}: an absolute path without `..`");
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use melissa_backup::status::{ItemResult, Report};

    use super::*;

    #[test]
    fn needs_attention_gets_the_failed_apps_and_the_drive() {
        let s = Status {
            ready: true,
            last_ok: Some(100),
            waiting_for_drive: Some(200),
            recovery_key_pending: true,
            last_backup: Some(Report {
                started: 300,
                finished: 400,
                ok: false,
                items: vec![
                    ItemResult::ok("state"),
                    ItemResult::ok("app:notes"),
                    ItemResult::failed("app:photos", "dump failed"),
                ],
                ..Report::default()
            }),
            ..Status::default()
        };
        let f = facts_of(&s);
        assert!(f.configured && f.waiting_for_drive && f.key_pending && !f.running);
        let run = f.last_run.unwrap();
        assert_eq!(run.failed_apps, ["photos"]);
        assert_eq!(run.ok_apps, 1);
        assert!(!run.whole && !run.ok);
        assert_eq!(
            (run.started, run.finished, f.last_ok),
            (300, 400, Some(100))
        );
    }
}
