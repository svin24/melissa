//! Settings → Help's "Copy diagnostics" (owner design 2026-11-28, Penpot "Draft —
//! Troubleshooting"): a text summary to paste when the owner asks someone for help.
//!
//! What goes in is a fixed set of facts (versions, the checks' results as fixed words, disk and
//! memory use; built by `settings::help`, never a name, address or label) and Melissa's last
//! warnings and errors. The log part is an allowlist, not a filter over log text:
//!
//! - [`TailLayer`] keeps WARN and ERROR events only, in memory ([`LogTail`], nothing is
//!   written anywhere), built from the event itself, never from its formatted text: its level,
//!   time, target (the module path) and fields.
//! - A field's value is kept only when the field's name is a safe kind (`status`, `count`,
//!   `elapsed_ms`, `port`, `kind`, ...; [`ALLOWED_KINDS`]) and the value is a number, a duration
//!   or one short lower-case word; anything else is `[left out]` and isn't even formatted.
//! - The message is kept only for Melissa's own events and only when its text ships in
//!   Melissa's executable as it is ([`shipped`]): a fixed message from our code, never one with
//!   something filled in. Otherwise it is `[message left out]`.
//!
//! Then every line, facts included, goes through [`redact`] as a second pass, and is cut at a
//! word's end after that. The page shows the exact text before it can leave ("Show what's
//! copied").

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    io::Read,
    sync::{Mutex, OnceLock},
};

use tracing::{
    field::{Field, Visit},
    Event, Level, Subscriber,
};
use tracing_subscriber::{layer::Context, Layer};

mod redact;
pub use redact::{cut_words, redact, OUT_CHARS};

/// How many events are kept (and copied).
pub const LOG_LINES: usize = 200;
/// A longer message is left out (a fixed message from our code is shorter).
const MESSAGE_CHARS: usize = 200;
/// Fields kept per event; more are counted.
const MAX_FIELDS: usize = 12;
/// The placeholder for a message that isn't known to be fixed text.
pub const MESSAGE_LEFT_OUT: &str = "[message left out]";
const LEFT_OUT: &str = "[left out]";

/// Field-name parts (split at `_`, `.` and `-`) whose values may be kept: counts, times, sizes,
/// ports, states. `code` only with another part (`exit_code`, `status_code`): a bare `code` is
/// a sign-in or setup code.
const ALLOWED_KINDS: &[&str] = &[
    "status",
    "code",
    "count",
    "total",
    "n",
    "len",
    "elapsed",
    "duration",
    "ms",
    "secs",
    "seconds",
    "millis",
    "bytes",
    "size",
    "port",
    "attempt",
    "attempts",
    "tries",
    "retries",
    "kind",
    "state",
    "phase",
    "reason",
    "result",
    "outcome",
    "mode",
    "level",
    "exit",
    "signal",
    "available",
];
/// Field-name parts that leave a value out even next to an allowed kind (`key_count`,
/// `user_state`).
const DENIED_PARTS: &[&str] = &[
    "token", "tokens", "key", "keys", "secret", "pass", "passwd", "password", "pwd", "pin", "otp",
    "auth", "cookie", "session", "name", "user", "username", "email", "host", "hostname", "addr",
    "address", "ip", "path", "file", "dir", "label", "title", "text", "url", "link", "invite",
    "setup",
];

/// One kept event: what the copy is built from.
#[derive(Debug, Clone)]
pub struct Captured {
    /// Unix seconds.
    pub at: u64,
    pub level: Level,
    /// The module path (fixed text from the code).
    pub target: &'static str,
    /// The message's text, for Melissa's own events when it is short; shown only when
    /// [`shipped`] finds it in the executable.
    pub message: Option<String>,
    /// Field names (fixed text from the code) and their values when allowed.
    pub fields: Vec<(&'static str, Option<String>)>,
    /// Fields past [`MAX_FIELDS`].
    pub more_fields: usize,
}

/// Melissa's last warnings and errors, in memory only.
pub struct LogTail {
    events: Mutex<VecDeque<Captured>>,
}

impl LogTail {
    pub fn new() -> Self {
        Self {
            events: Mutex::new(VecDeque::with_capacity(LOG_LINES)),
        }
    }

    pub fn push(&self, ev: Captured) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if events.len() == LOG_LINES {
            events.pop_front();
        }
        events.push_back(ev);
    }

    /// The events kept now, oldest first.
    pub fn events(&self) -> Vec<Captured> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// The layer that fills this tail.
    pub fn layer(&'static self) -> TailLayer {
        TailLayer(self)
    }
}

impl Default for LogTail {
    fn default() -> Self {
        Self::new()
    }
}

/// The server's log tail (one per process).
pub fn log_tail() -> &'static LogTail {
    static TAIL: OnceLock<LogTail> = OnceLock::new();
    TAIL.get_or_init(LogTail::new)
}

/// A `tracing_subscriber` layer that records WARN and ERROR events into a [`LogTail`] field by
/// field (see the module docs for what is kept).
pub struct TailLayer(&'static LogTail);

impl<S: Subscriber> Layer<S> for TailLayer {
    fn on_event(&self, event: &Event<'_>, _cx: Context<'_, S>) {
        let meta = event.metadata();
        // ERROR < WARN < INFO in `Level`'s order (by verbosity).
        if *meta.level() > Level::WARN {
            return;
        }
        let mut ev = Captured {
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            level: *meta.level(),
            target: meta.target(),
            message: None,
            fields: Vec::new(),
            more_fields: 0,
        };
        let ours = ours(meta.target());
        event.record(&mut Visitor { ours, ev: &mut ev });
        self.0.push(ev);
    }
}

fn ours(target: &str) -> bool {
    target == "melissa" || target.starts_with("melissa_") || target.starts_with("melissa::")
}

struct Visitor<'a> {
    ours: bool,
    ev: &'a mut Captured,
}

impl Visitor<'_> {
    fn message(&mut self, text: String) {
        if self.ours && text.chars().count() <= MESSAGE_CHARS {
            self.ev.message = Some(text);
        }
    }

    fn field(&mut self, field: &Field, value: Option<String>) {
        if self.ev.fields.len() >= MAX_FIELDS {
            self.ev.more_fields += 1;
            return;
        }
        let value = value.and_then(|v| safe_value(&v));
        self.ev.fields.push((field.name(), value));
    }
}

impl Visit for Visitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            return self.message(value.to_string());
        }
        let v = allowed_name(field.name()).then(|| value.to_string());
        self.field(field, v);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        let v = allowed_name(field.name()).then(|| value.to_string());
        self.field(field, v);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        let v = allowed_name(field.name()).then(|| value.to_string());
        self.field(field, v);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        let v = allowed_name(field.name()).then(|| value.to_string());
        self.field(field, v);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        let v = allowed_name(field.name()).then(|| value.to_string());
        self.field(field, v);
    }

    fn record_error(&mut self, field: &Field, _value: &(dyn std::error::Error + 'static)) {
        // An error's text says what failed with what (paths, addresses): never kept.
        self.field(field, None);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            // The message's text; kept (for now) only when it is ours and short.
            if self.ours {
                return self.message(format!("{value:?}"));
            }
            return;
        }
        // A value whose field isn't allowed is never formatted.
        let v = allowed_name(field.name()).then(|| {
            let s = format!("{value:?}");
            // `?value` of a string is quoted.
            match s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                Some(inner) => inner.to_string(),
                None => s,
            }
        });
        self.field(field, v);
    }
}

/// A field whose value may be kept: one of its parts is an [`ALLOWED_KINDS`] word and none is a
/// [`DENIED_PARTS`] word (a bare `code` isn't allowed).
pub fn allowed_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let parts: Vec<&str> = lower
        .split(['_', '.', '-'])
        .filter(|p| !p.is_empty())
        .collect();
    if parts.as_slice() == ["code"] {
        return false;
    }
    parts.iter().any(|p| ALLOWED_KINDS.contains(p))
        && !parts.iter().any(|p| DENIED_PARTS.contains(p))
}

/// A value kept as it is: a number (`12`, `-3`, `0.25`), a duration (`15ms`, `1.5s`, `2m`) or
/// one lower-case word (`[a-z_-]{1,32}`: `ready`, `not_found`, `true`).
pub fn safe_value(v: &str) -> Option<String> {
    let number = |s: &str| {
        let s = s.strip_prefix('-').unwrap_or(s);
        let (int, frac) = s.split_once('.').unwrap_or((s, ""));
        (1..=20).contains(&int.len())
            && int.bytes().all(|b| b.is_ascii_digit())
            && frac.len() <= 9
            && frac.bytes().all(|b| b.is_ascii_digit())
            && !(s.contains('.') && frac.is_empty())
    };
    let duration = || {
        ["ns", "µs", "us", "ms", "s", "m", "h", "min"]
            .iter()
            .any(|unit| {
                v.strip_suffix(unit)
                    .is_some_and(|n| !n.starts_with('-') && number(n))
            })
    };
    let word = (1..=32).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_' || b == b'-');
    (number(v) || duration() || word).then(|| v.to_string())
}

/// The log part of the copy: one line per kept event (not redacted yet; [`text`] does that).
/// `shipped` says which messages are fixed text (normally [`shipped`]).
pub fn log_lines(events: &[Captured], shipped: &dyn Fn(&[&str]) -> Vec<bool>) -> Vec<String> {
    let messages: Vec<&str> = events.iter().filter_map(|e| e.message.as_deref()).collect();
    let verdicts = shipped(&messages);
    let mut verdict = verdicts.into_iter();
    events
        .iter()
        .map(|e| {
            let message = match &e.message {
                Some(m) if verdict.next().unwrap_or(false) => m.as_str(),
                _ => MESSAGE_LEFT_OUT,
            };
            let at = jiff::Timestamp::from_second(i64::try_from(e.at).unwrap_or(0))
                .map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
                .unwrap_or_default();
            let mut line = format!("{at} {} {}: {message}", e.level, e.target);
            for (name, value) in &e.fields {
                line.push(' ');
                line.push_str(name);
                line.push('=');
                line.push_str(value.as_deref().unwrap_or(LEFT_OUT));
            }
            if e.more_fields > 0 {
                line.push_str(&format!(" (+{} more fields)", e.more_fields));
            }
            line
        })
        .collect()
}

/// Which of `texts` appear, byte for byte, in Melissa's own executable: text that ships in the
/// binary is fixed text from the code, so it can't be anyone's data. One pass over the file
/// (verdicts are remembered); `false` for all when the file can't be read.
pub fn shipped(texts: &[&str]) -> Vec<bool> {
    static KNOWN: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let known = KNOWN.get_or_init(Mutex::default);
    let mut out: Vec<Option<bool>> = {
        let known = known.lock().unwrap_or_else(|e| e.into_inner());
        texts.iter().map(|t| known.get(*t).copied()).collect()
    };
    let mut ask: Vec<&str> = texts
        .iter()
        .zip(&out)
        .filter(|(_, v)| v.is_none())
        .map(|(t, _)| *t)
        .collect();
    ask.sort_unstable();
    ask.dedup();
    if !ask.is_empty() {
        let found = in_executable(&ask);
        let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
        // A bounded memory: forget all when it grows large (it only costs another pass).
        if known.len() > 4096 {
            known.clear();
        }
        for (t, f) in ask.iter().zip(found) {
            known.insert((*t).to_string(), f);
        }
        for (slot, t) in out.iter_mut().zip(texts) {
            if slot.is_none() {
                *slot = known.get(*t).copied();
            }
        }
    }
    out.into_iter().map(|v| v.unwrap_or(false)).collect()
}

/// Which of `needles` (non-empty) occur in the running executable.
fn in_executable(needles: &[&str]) -> Vec<bool> {
    const CHUNK: usize = 4 << 20;
    let mut found = vec![false; needles.len()];
    let file = std::fs::File::open("/proc/self/exe")
        .or_else(|_| std::env::current_exe().and_then(std::fs::File::open));
    let Ok(mut file) = file else {
        return found;
    };
    let Ok(ac) = aho_corasick::AhoCorasick::new(needles) else {
        return found;
    };
    // A match can span two chunks: keep the longest needle's length less one.
    let keep = needles
        .iter()
        .map(|n| n.len())
        .max()
        .unwrap_or(0)
        .saturating_sub(1);
    let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + keep);
    loop {
        let start = buf.len();
        buf.resize(start + CHUNK, 0);
        let n = loop {
            match file.read(&mut buf[start..]) {
                Ok(n) => break n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return vec![false; needles.len()],
            }
        };
        buf.truncate(start + n);
        if n == 0 {
            break;
        }
        for m in ac.find_overlapping_iter(buf.as_slice()) {
            if let Some(f) = found.get_mut(m.pattern().as_usize()) {
                *f = true;
            }
        }
        if found.iter().all(|f| *f) {
            break;
        }
        let cut = buf.len().saturating_sub(keep);
        buf.drain(..cut);
    }
    found
}

/// The whole text: the facts, then the log lines under a rule, every line redacted (then cut
/// at a word's end). `names`: the people's names (each becomes `[person]`).
pub fn text(facts: &[String], log: &[String], names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = facts.iter().map(|l| redact(l, names)).collect();
    out.push(format!(
        "--- last {} warnings and errors (fixed fields only) ---",
        log.len()
    ));
    out.extend(log.iter().map(|l| redact(l, names)));
    out
}

#[cfg(test)]
mod tests;
