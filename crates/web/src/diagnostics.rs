//! Settings → Help's "Copy diagnostics" (owner design 2026-11-28, Penpot "Draft —
//! Troubleshooting"): a text summary to paste when the owner asks someone for help.
//!
//! What goes in is a fixed set of facts (versions, the checks' results, app and agent states,
//! disk and memory use; built by `settings::help`) and Melissa's own last log lines, kept in
//! memory by [`LogTail`] (the server tees its log output there). Every line, facts included,
//! goes through [`redact`] before it is shown or copied, and the page shows the exact text
//! before it can leave ("Show what's copied").
//!
//! [`redact`] leaves out what could identify a person or open something: passwords, keys and
//! tokens (by the field they are in, by known prefixes, and any long random-looking run),
//! links, email addresses, IP addresses (loopback stays), Tailscale names (`*.ts.net`), file
//! names, the people's names and chat text in fields such as `prompt=` or `text=`. It catches
//! accidents in log lines, not a determined writer: the facts are chosen so that they need
//! no filtering.

use std::{
    collections::VecDeque,
    io,
    sync::{Mutex, OnceLock},
};

/// How many log lines are kept (and copied).
pub const LOG_LINES: usize = 200;
/// A longer log line is cut (before redaction, so a cut secret is still a long run).
const LINE_CHARS: usize = 400;
/// A copied line is cut to this after redaction.
const OUT_CHARS: usize = 300;

/// Melissa's last log lines, in memory only (nothing is written anywhere).
pub struct LogTail {
    lines: Mutex<VecDeque<String>>,
}

impl LogTail {
    fn new() -> Self {
        Self {
            lines: Mutex::new(VecDeque::with_capacity(LOG_LINES)),
        }
    }

    /// Take what the log writer wrote: whole lines (the formatter writes one event at a time).
    pub fn push(&self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        for line in text.split('\n') {
            let line = strip_ansi(line);
            let line = line.trim_end();
            if line.is_empty() {
                continue;
            }
            if lines.len() == LOG_LINES {
                lines.pop_front();
            }
            lines.push_back(line.chars().take(LINE_CHARS).collect());
        }
    }

    /// The lines kept now, oldest first (not redacted yet).
    pub fn lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// A writer for the log formatter (`tracing_subscriber`'s `with_writer`).
    pub fn writer(&'static self) -> TailWriter {
        TailWriter(self)
    }
}

/// Writes into a [`LogTail`]; never fails.
pub struct TailWriter(&'static LogTail);

impl io::Write for TailWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.push(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The server's log tail (one per process).
pub fn log_tail() -> &'static LogTail {
    static TAIL: OnceLock<LogTail> = OnceLock::new();
    TAIL.get_or_init(LogTail::new)
}

/// Terminal colour codes (`ESC [ ... letter`) and other control characters out.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\t' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// The whole text: the facts, then the log lines under a rule, every line redacted.
/// `names`: the people's names (each becomes `[person]`).
pub fn text(facts: &[String], log: &[String], names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = facts.iter().map(|l| redact(l, names)).collect();
    out.push(format!("--- last {} log lines ---", log.len()));
    out.extend(log.iter().map(|l| redact(l, names)));
    out
}

/// Field names whose value is left out: secrets, sign-in material, chat text.
const SECRET_FIELDS: &[&str] = &[
    "pass",
    "pwd",
    "secret",
    "token",
    "key",
    "auth",
    "cookie",
    "session",
    "credential",
    "bearer",
    "csrf",
    "signature",
    "private",
    "cert",
];
/// Field names left out only when they are exactly this (`code=` is a sign-in code, `exit_code=`
/// is not).
const SECRET_EXACT: &[&str] = &["code", "otp", "pin", "sig"];
const CHAT_FIELDS: &[&str] = &[
    "prompt",
    "text",
    "content",
    "body",
    "reply",
    "chat",
    "message_text",
    "query",
    "args",
    "input",
    "output",
    "stdin",
    "stdout",
    "stderr",
    "transcript",
    "instruction",
    "title",
];
/// Prefixes of well-known token formats (hidden from 8 characters on).
const TOKEN_PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "pk_",
    "rk_",
    "tskey-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xapp-",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
    "eyJ",
    "hf_",
    "npm_",
];
/// A random-looking run this long is taken for a secret.
const LONG_RUN: usize = 24;

const LEFT_OUT: &str = "[left out]";

/// One line with everything [`text`] promises to leave out replaced.
pub fn redact(line: &str, names: &[String]) -> String {
    let line = strip_ansi(line);
    let line: String = line.chars().take(LINE_CHARS).collect();
    let lower = line.to_ascii_lowercase();
    if lower.contains("-----begin") || lower.contains("private key") {
        return "[left out: key material]".into();
    }
    let line = bearer(&line);
    let line = fields(&line);
    let line = words(&line, names);
    let mut out: String = line.chars().take(OUT_CHARS).collect();
    if line.chars().count() > OUT_CHARS {
        out.push('…');
    }
    out
}

fn is_field_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// `password=...`, `"token": "..."`, `text="..."`: the value left out. A field name counts when
/// it contains one of the words (`api_key`, `x-auth-token`, `session_id`).
fn fields(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        // A field name starts here?
        if is_field_char(chars[i]) && (i == 0 || !is_field_char(chars[i - 1])) {
            let start = i;
            let mut j = i;
            while j < chars.len() && is_field_char(chars[j]) {
                j += 1;
            }
            let name: String = chars[start..j].iter().collect::<String>().to_lowercase();
            // Optional closing quote of a JSON key, spaces, then `=` or `:`.
            let mut k = j;
            if k < chars.len() && chars[k] == '"' {
                k += 1;
            }
            while k < chars.len() && chars[k] == ' ' {
                k += 1;
            }
            let sep = k < chars.len() && (chars[k] == '=' || chars[k] == ':');
            // `tokens_in=12` is a count, not a token.
            let sensitive = (SECRET_FIELDS.iter().any(|w| name.contains(w))
                && !name.contains("tokens"))
                || SECRET_EXACT.contains(&name.as_str())
                || CHAT_FIELDS
                    .iter()
                    .any(|w| name == *w || name.ends_with(&format!("_{w}")));
            // `10:41:02` and `https:` are not fields.
            let not_time = !name.chars().all(|c| c.is_ascii_digit());
            if sep && sensitive && not_time && !(chars[k] == ':' && chars.get(k + 1) == Some(&'/'))
            {
                out.extend(&chars[start..=k]);
                let mut v = k + 1;
                while v < chars.len() && chars[v] == ' ' {
                    out.push(' ');
                    v += 1;
                }
                if v < chars.len() {
                    let end = value_end(&chars, v);
                    if end > v {
                        let quoted = chars[v] == '"' || chars[v] == '\'';
                        if quoted {
                            out.push(chars[v]);
                        }
                        out.push_str(LEFT_OUT);
                        if quoted && end - 1 > v && chars[end - 1] == chars[v] {
                            out.push(chars[v]);
                        }
                    }
                    i = end;
                } else {
                    i = v;
                }
                continue;
            }
            out.extend(&chars[start..j]);
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Where a value starting at `v` ends: after its closing quote (backslash escapes skipped; the
/// line's end if it never closes), else at whitespace, `,`, `;`, `&` or a closing bracket.
fn value_end(chars: &[char], v: usize) -> usize {
    let q = chars[v];
    if q == '"' || q == '\'' {
        let mut e = v + 1;
        while e < chars.len() {
            if chars[e] == '\\' {
                e += 2;
                continue;
            }
            if chars[e] == q {
                return e + 1;
            }
            e += 1;
        }
        return chars.len();
    }
    let mut e = v;
    while e < chars.len()
        && !chars[e].is_whitespace()
        && !matches!(chars[e], ',' | ';' | '&' | '}' | ')' | ']')
    {
        e += 1;
    }
    e
}

/// `Bearer <token>` / `Basic <token>`: the token left out.
fn bearer(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut skip = false;
    for (n, part) in line.split(' ').enumerate() {
        if n > 0 {
            out.push(' ');
        }
        if skip && !part.is_empty() {
            out.push_str(LEFT_OUT);
            skip = false;
            continue;
        }
        out.push_str(part);
        let p = part
            .trim_matches(|c: char| !c.is_ascii_alphabetic())
            .to_ascii_lowercase();
        skip = p == "bearer" || p == "basic";
    }
    out
}

fn is_delim(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '`'
        )
}

/// Word by word: links, email addresses, Tailscale names, addresses, secrets, file names,
/// people's names.
fn words(line: &str, names: &[String]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            out.push_str(&one_word(word, names));
            word.clear();
        }
    };
    for c in line.chars() {
        if is_delim(c) {
            flush(&mut word, &mut out);
            out.push(c);
        } else {
            word.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

fn one_word(word: &str, names: &[String]) -> String {
    // Our own placeholders stay as they are.
    if word.starts_with('[') {
        return word.to_string();
    }
    let lower = word.to_ascii_lowercase();
    if lower.contains("://") || lower.starts_with("www.") || lower.starts_with("mailto:") {
        return "[link]".into();
    }
    if is_email(word) {
        return "[email]".into();
    }
    if lower.contains(".ts.net") || lower.contains(".beta.tailscale.net") {
        return "[tailnet name]".into();
    }
    let word = ipv4(word);
    let word = ipv6(&word);
    let word = secrets(&word);
    let word = file_name(&word);
    person(&word, names)
}

fn is_email(word: &str) -> bool {
    let w = word.trim_end_matches(['.', ':', '!', '?']);
    let Some((local, domain)) = w.rsplit_once('@') else {
        return false;
    };
    let local = local.rsplit(['=', ':']).next().unwrap_or(local);
    !local.is_empty()
        && domain.contains('.')
        && domain
            .rsplit('.')
            .next()
            .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Dotted quads (each part 0–255) not part of a longer number run; loopback and 0.0.0.0 stay.
fn ipv4(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit()
            && (i == 0 || !(chars[i - 1].is_ascii_digit() || chars[i - 1] == '.'))
        {
            // Up to four dot-separated parts.
            let mut j = i;
            let mut parts = 0;
            let mut ok = true;
            loop {
                let s = j;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
                let part: String = chars[s..j].iter().collect();
                if part.is_empty()
                    || part.len() > 3
                    || part.parse::<u16>().map_or(true, |n| n > 255)
                {
                    ok = false;
                    break;
                }
                parts += 1;
                if parts == 4 || j >= chars.len() || chars[j] != '.' {
                    break;
                }
                j += 1;
            }
            let followed = j < chars.len()
                && (chars[j].is_ascii_digit()
                    || (chars[j] == '.' && chars.get(j + 1).is_some_and(char::is_ascii_digit)));
            if ok && parts == 4 && !followed {
                let ip: String = chars[i..j].iter().collect();
                if ip.starts_with("127.") || ip == "0.0.0.0" {
                    out.push_str(&ip);
                } else {
                    out.push_str("[address]");
                }
                i = j;
                continue;
            }
            // Not an address: copy the digits run as it is.
            let mut k = i;
            while k < chars.len() && (chars[k].is_ascii_digit() || chars[k] == '.') {
                k += 1;
            }
            out.extend(&chars[i..k]);
            i = k;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// IPv6 addresses (and MAC addresses): a run of hex digits and colons with `::` or at least five
/// colons. `::1` stays; times (`10:41:02`) don't match.
fn ipv6(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_hexdigit() || c == ':' {
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_hexdigit() || chars[j] == ':' || chars[j] == '.')
            {
                j += 1;
            }
            let run: String = chars[i..j].iter().collect();
            let colons = run.matches(':').count();
            let hex = run.chars().any(|c| c.is_ascii_hexdigit());
            // Whole runs only: `melissa_web::settings` is a path, not an address.
            let word_char = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
            let alone =
                !word_char(i.checked_sub(1).and_then(|p| chars.get(p))) && !word_char(chars.get(j));
            let address = alone && hex && (run.contains("::") && colons >= 2 || colons >= 5);
            if address && run != "::1" {
                out.push_str("[address]");
            } else {
                out.push_str(&run);
            }
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '_' | '-' | '=' | '.' | '~')
}

/// Known token prefixes, and any long run that mixes letters and digits (keys, hashes, ids).
fn secrets(word: &str) -> String {
    let mut out = String::new();
    // Pieces between `/`, `:`, `=` and `@` are judged one by one.
    let mut piece = String::new();
    let judge = |piece: &mut String, out: &mut String| {
        if piece.is_empty() {
            return;
        }
        let t: &str = piece;
        let prefixed = TOKEN_PREFIXES
            .iter()
            .any(|p| t.starts_with(p) && t.len() >= p.len() + 8);
        let long = t.chars().filter(|c| is_token_char(*c)).count() >= LONG_RUN
            && t.chars().all(is_token_char)
            && t.chars().any(|c| c.is_ascii_digit())
            && t.chars().any(|c| c.is_ascii_alphabetic());
        if prefixed || long {
            out.push_str(LEFT_OUT);
        } else {
            out.push_str(t);
        }
        piece.clear();
    };
    for c in word.chars() {
        if matches!(c, '/' | ':' | '=' | '@' | '?' | '#') {
            judge(&mut piece, &mut out);
            out.push(c);
        } else {
            piece.push(c);
        }
    }
    judge(&mut piece, &mut out);
    out
}

/// A path's last part with an extension (`/srv/files/tax-2025.pdf`, `~/notes.txt`) becomes
/// `[file]`; the directories stay (they say where, not what).
fn file_name(word: &str) -> String {
    let path_like = word.starts_with('/') || word.starts_with("~/") || word.starts_with("./");
    if !path_like || !word.contains('/') {
        return word.to_string();
    }
    let trimmed = word.trim_end_matches([':', '.']);
    let tail = &word[trimmed.len()..];
    match trimmed.rsplit_once('/') {
        Some((dir, last)) if last.contains('.') && !last.starts_with('.') && last.len() > 2 => {
            format!("{dir}/[file]{tail}")
        }
        _ => word.to_string(),
    }
}

/// A person's name as a whole word (any case), 3 characters or more.
fn person(word: &str, names: &[String]) -> String {
    let mut out = word.to_string();
    for name in names.iter().filter(|n| n.chars().count() >= 3) {
        let lower_name = name.to_lowercase();
        let mut result = String::new();
        let mut rest = out.as_str();
        loop {
            let lower_rest = rest.to_lowercase();
            // Byte offsets match only when lowercasing kept lengths (ASCII and most text).
            let found = (lower_rest.len() == rest.len())
                .then(|| lower_rest.find(&lower_name))
                .flatten();
            let Some(at) = found else {
                result.push_str(rest);
                break;
            };
            let end = at + lower_name.len();
            let before = rest[..at].chars().next_back();
            let after = rest[end..].chars().next();
            let bounded = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
            if bounded(before) && bounded(after) {
                result.push_str(&rest[..at]);
                result.push_str("[person]");
            } else {
                result.push_str(&rest[..end]);
            }
            rest = &rest[end..];
        }
        out = result;
    }
    out
}

#[cfg(test)]
mod tests;
