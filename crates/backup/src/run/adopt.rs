//! The `adopt.json` request: use the backups already on a drive (a new device, or this one
//! after a factory reset), with the recovery key the owner typed.
//!
//! The key never leaves this request's handling: [`crate::request::take`] removes the file as
//! it reads it, the request is never held for a later run, and neither the status, the
//! journal nor an error message ever holds it ([`crate::key::RecoveryKey`]'s `Debug` hides it;
//! messages here are fixed words). The outcome goes into `status.json` as
//! [`AdoptOutcome`] (`last_adopt`).
//!
//! Wrong keys are rate limited: after [`MAX_WRONG_KEYS`] within [`WRONG_KEY_WINDOW`] seconds
//! the next ones are refused without trying them until the window has passed
//! ([`ATTEMPTS_FILE`], root 0600 in the config directory).

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Device;
use crate::{
    at,
    config::target_allowed,
    fsutil,
    key::RecoveryKey,
    marker,
    request::AdoptRequest,
    status::{AdoptError, AdoptOutcome},
    BackupError, DRIVES_DIR,
};

/// Recent wrong keys (`{"wrong": [unix seconds]}`), in the config directory (root 0600).
pub const ATTEMPTS_FILE: &str = "adopt-attempts.json";
pub const MAX_WRONG_KEYS: usize = 5;
pub const WRONG_KEY_WINDOW: i64 = 15 * 60;
/// The problem (and message) when an adopt came while another run held the lock.
pub const BUSY: &str = "busy, try again";

#[derive(Debug, Default, Serialize, Deserialize)]
struct Attempts {
    #[serde(default)]
    wrong: Vec<i64>,
}

/// The outcome for an adopt request dropped because another run held the lock.
pub fn busy(now: i64) -> AdoptOutcome {
    AdoptOutcome {
        at: now,
        ok: false,
        error: Some(AdoptError::Other),
        message: Some("Another backup or restore is running. Try again in a minute.".into()),
        retry_after: None,
    }
}

fn failed(now: i64, error: AdoptError, message: impl Into<String>) -> AdoptOutcome {
    AdoptOutcome {
        at: now,
        ok: false,
        error: Some(error),
        message: Some(message.into()),
        retry_after: None,
    }
}

impl Device<'_> {
    /// Handle `adopt.json`: the outcome goes into the status (`last_adopt`; also on failure,
    /// which is not an error of the unit), and after success the list of runs is written.
    pub(crate) fn handle_adopt(&self, req: &AdoptRequest) -> Result<(), BackupError> {
        let outcome = self.adopt_request(req, crate::now());
        let ok = outcome.ok;
        match &outcome.message {
            Some(m) if !ok => tracing::warn!("backup: adopting {}: {m}", req.target.display()),
            _ => tracing::info!("backup: using the backups on {}", req.target.display()),
        }
        self.update_status(|s| {
            s.running = None;
            if ok {
                s.problem = None;
            }
            s.last_adopt = Some(outcome);
        })?;
        if ok {
            if let Err(e) = self.list() {
                tracing::warn!("backup: listing the adopted backups: {e}");
            }
        }
        Ok(())
    }

    /// Check, try and record one adopt request at `now`.
    pub fn adopt_request(&self, req: &AdoptRequest, now: i64) -> AdoptOutcome {
        let roots = [at(&self.root, DRIVES_DIR)];
        let roots: Vec<&Path> = roots.iter().map(std::path::PathBuf::as_path).collect();
        if !target_allowed(&req.target, &roots) {
            return failed(
                now,
                AdoptError::Other,
                format!("A backup drive must be below {}.", DRIVES_DIR),
            );
        }
        let target = req.target.clone();
        if let Err(e) = self.check_drive(&target) {
            return failed(now, AdoptError::DriveMissing, e.to_string());
        }
        let m = match marker::read(&target) {
            Ok(Some(m)) => m,
            Ok(None) => {
                return failed(
                    now,
                    AdoptError::NotMelissa,
                    "There are no Melissa backups on this drive.",
                )
            }
            Err(e @ BackupError::DriveMissing(_)) => {
                return failed(now, AdoptError::DriveMissing, e.to_string())
            }
            Err(e) => return failed(now, AdoptError::NotMelissa, e.to_string()),
        };
        // A key typed for backups whose marker says they aren't encrypted: someone may have
        // swapped the drive's contents. Never ignore the key and go on without encryption.
        if !m.encrypted && req.key.as_deref().is_some_and(|k| !k.trim().is_empty()) {
            return failed(
                now,
                AdoptError::NotMelissa,
                "The backups on this drive aren't encrypted, but a recovery key was entered. \
                 Melissa won't use them.",
            );
        }
        let mut wrong = self.wrong_keys(now);
        let key = if m.encrypted {
            if wrong.len() >= MAX_WRONG_KEYS {
                let until = wrong.iter().min().copied().unwrap_or(now) + WRONG_KEY_WINDOW;
                return AdoptOutcome {
                    retry_after: Some(until),
                    ..failed(
                        now,
                        AdoptError::RateLimited,
                        "Too many wrong recovery keys. Wait a few minutes, then try again.",
                    )
                };
            }
            let Some(typed) = req.key.as_deref() else {
                return failed(
                    now,
                    AdoptError::WrongKey,
                    "These backups are encrypted: enter the recovery key.",
                );
            };
            match RecoveryKey::parse(typed) {
                Ok(k) => Some(k),
                // The parse error could quote a character of it: fixed words instead.
                Err(_) => {
                    return failed(
                        now,
                        AdoptError::WrongKey,
                        "That is not a recovery key. Check it for typos.",
                    )
                }
            }
        } else {
            None
        };
        let mut config = match self.config() {
            Ok(c) => c,
            Err(e) => return failed(now, AdoptError::Other, e.to_string()),
        };
        config.target = Some(target);
        match self.adopt(&mut config, key) {
            Ok(()) => {
                self.save_wrong_keys(&[]);
                AdoptOutcome {
                    at: now,
                    ok: true,
                    error: None,
                    message: None,
                    retry_after: None,
                }
            }
            Err(BackupError::WrongKey) => {
                wrong.push(now);
                self.save_wrong_keys(&wrong);
                let limited = wrong.len() >= MAX_WRONG_KEYS;
                AdoptOutcome {
                    retry_after: limited
                        .then(|| wrong.iter().min().copied().unwrap_or(now) + WRONG_KEY_WINDOW),
                    ..failed(
                        now,
                        AdoptError::WrongKey,
                        "The recovery key does not open these backups.",
                    )
                }
            }
            Err(e @ (BackupError::WrongRepository(_) | BackupError::NoRepository)) => {
                failed(now, AdoptError::NotMelissa, e.to_string())
            }
            Err(e @ BackupError::DriveMissing(_)) => {
                failed(now, AdoptError::DriveMissing, e.to_string())
            }
            Err(e) => failed(now, AdoptError::Other, e.to_string()),
        }
    }

    /// The wrong keys within the window before `now`.
    fn wrong_keys(&self, now: i64) -> Vec<i64> {
        let path = self.config_dir().join(ATTEMPTS_FILE);
        let a: Attempts = match fsutil::read_small(&path, 4096) {
            Ok(Some(t)) => serde_json::from_str(&t).unwrap_or_default(),
            Ok(None) => Attempts::default(),
            Err(e) => {
                tracing::warn!("backup: {e}");
                Attempts::default()
            }
        };
        a.wrong
            .into_iter()
            .filter(|t| *t <= now && now - t < WRONG_KEY_WINDOW)
            .collect()
    }

    fn save_wrong_keys(&self, wrong: &[i64]) {
        let path = self.config_dir().join(ATTEMPTS_FILE);
        let saved = if wrong.is_empty() {
            fsutil::remove_any(&path)
        } else {
            serde_json::to_vec(&Attempts {
                wrong: wrong.to_vec(),
            })
            .map_err(|e| BackupError::Failed(e.to_string()))
            .and_then(|text| {
                fsutil::ensure_dir(&self.config_dir(), 0o700)?;
                fsutil::write_atomic(&path, &text, 0o600, false)
            })
        };
        if let Err(e) = saved {
            tracing::warn!("backup: recording wrong recovery keys: {e}");
        }
    }
}
