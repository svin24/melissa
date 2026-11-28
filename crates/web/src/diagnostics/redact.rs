//! The second pass over every diagnostics line (the first keeps only allowed fields, see
//! [`super::TailLayer`]). It leaves out what could identify a person or open something:
//! passwords, keys and tokens (by the field they are in, by known prefixes and formats, and any
//! long random-looking run), links, email and `user@host` addresses, IP addresses (loopback
//! stays), Tailscale and home-network host names, the user part of home directories, file names,
//! the people's names and chat text. It catches what slips past the first pass; it is not a
//! promise on its own.

/// A copied line is cut to this many characters (after redaction, at a word's end).
pub const OUT_CHARS: usize = 400;

/// Field names whose value is left out when they contain one of these: secrets, sign-in
/// material.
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
/// Field names (alone or as the last part: `reply_text`, `socket_path`) whose value is chat
/// text, a file's place or a name.
const WORDS_FIELDS: &[&str] = &[
    "prompt",
    "text",
    "content",
    "body",
    "reply",
    "chat",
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
    "path",
    "file",
    "filename",
    "dir",
    "home",
    "cwd",
    "user",
    "username",
    "label",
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
/// Words that come before a credential in an `Authorization` header.
const AUTH_SCHEMES: &[&str] = &["bearer", "basic", "digest", "negotiate"];
/// Host name endings of home networks (and mDNS).
const LOCAL_SUFFIXES: &[&str] = &[
    ".home.arpa",
    ".localdomain",
    ".local",
    ".lan",
    ".internal",
    ".intranet",
    ".home",
    ".corp",
    ".private",
];
/// Directories whose next part is a user's name.
const HOME_DIRS: &[&str] = &["/home/", "/Users/"];
/// A random-looking run this long is taken for a secret.
const LONG_RUN: usize = 24;

pub(super) const LEFT_OUT: &str = "[left out]";

/// One line with everything the module promises to leave out replaced, then cut to
/// [`OUT_CHARS`] at a word's end (never before redaction: a cut secret could slip through).
/// `names`: the people's names (each becomes `[person]`).
pub fn redact(line: &str, names: &[String]) -> String {
    let line = strip_ansi(line);
    let lower = line.to_ascii_lowercase();
    if lower.contains("-----begin") || lower.contains("private key") {
        return "[left out: key material]".into();
    }
    let line = bearer(&line);
    let line = fields(&line);
    let line = words(&line, names);
    cut_words(&line, OUT_CHARS)
}

/// `s` cut to at most `max` characters at a space (with `…`), never in the middle of a word; a
/// first word longer than `max` is dropped whole.
pub fn cut_words(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    // Room for the `…`.
    let limit = max.saturating_sub(1);
    let mut end = 0;
    for (n, (i, c)) in s.char_indices().enumerate() {
        if n > limit {
            break;
        }
        if c == ' ' {
            end = i;
        }
    }
    let kept = s[..end].trim_end();
    if kept.is_empty() {
        "…".into()
    } else {
        format!("{kept} …")
    }
}

/// Terminal colour codes (`ESC [ ... letter`) and other control characters out.
pub(super) fn strip_ansi(s: &str) -> String {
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
        if c == '\t' || c == '\n' || c == '\r' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

fn is_field_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn sensitive_name(name: &str) -> bool {
    // `tokens_in=12` is a count, not a token.
    (SECRET_FIELDS.iter().any(|w| name.contains(w)) && !name.contains("tokens"))
        || SECRET_EXACT.contains(&name)
        || WORDS_FIELDS.iter().any(|w| {
            name == *w || name.ends_with(&format!("_{w}")) || name.ends_with(&format!(".{w}"))
        })
}

/// At `i`: `\"` (an escaped quote, JSON inside a quoted value), `"` or nothing; how many
/// characters it takes.
fn quote_at(chars: &[char], i: usize) -> usize {
    match (chars.get(i), chars.get(i + 1)) {
        (Some('\\'), Some('"')) => 2,
        (Some('"'), _) => 1,
        _ => 0,
    }
}

/// `password=...`, `"token": "..."`, `{\"pass\":\"...\"}`, `text=...`: the value left out. A
/// field name counts when it contains one of the secret words (`api_key`, `x-auth-token`,
/// `session_id`) or ends in one of the words fields.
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
            // Optional closing quote of a JSON key (escaped or not), spaces, then `=` or `:`.
            let mut k = j + quote_at(&chars, j);
            while k < chars.len() && chars[k] == ' ' {
                k += 1;
            }
            let sep = k < chars.len() && (chars[k] == '=' || chars[k] == ':');
            // `10:41:02` and `https:` are not fields; `melissa_web::auth:` is a module path.
            let not_time = !name.chars().all(|c| c.is_ascii_digit());
            let module = start >= 2 && chars[start - 1] == ':' && chars[start - 2] == ':';
            // A value the first pass left out already stays as it is.
            let placeholder = {
                let mut v = k + 1;
                while v < chars.len() && chars[v] == ' ' {
                    v += 1;
                }
                chars[v.min(chars.len())..]
                    .iter()
                    .take(LEFT_OUT.len())
                    .copied()
                    .eq(LEFT_OUT.chars())
            };
            if placeholder {
                out.extend(&chars[start..j]);
                i = j;
                continue;
            }
            if sep
                && !module
                && sensitive_name(&name)
                && not_time
                && !(chars[k] == ':' && chars.get(k + 1) == Some(&'/'))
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
                        let q = quote_at(&chars, v);
                        out.extend(&chars[v..v + q]);
                        out.push_str(LEFT_OUT);
                        if q > 0 && end >= v + 2 * q && quote_at(&chars, end - q) == q {
                            out.extend(&chars[end - q..end]);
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

/// Where a value starting at `v` ends. A quoted one (`"`, `'` or an escaped `\"`): after its
/// closing quote (escapes skipped; the line's end if it never closes). An unquoted one can be
/// several words (`password=correct horse battery staple`): it runs to the next field
/// (`name=`, `name:`), a closing bracket or the line's end.
fn value_end(chars: &[char], v: usize) -> usize {
    let q = chars[v];
    if quote_at(chars, v) == 2 {
        // `\"...\"`: up to the next escaped quote.
        let mut e = v + 2;
        while e + 1 < chars.len() {
            if chars[e] == '\\' && chars[e + 1] == '"' {
                return e + 2;
            }
            e += 1;
        }
        return chars.len();
    }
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
    while e < chars.len() {
        let c = chars[e];
        if matches!(c, '}' | ')' | ']') {
            return e;
        }
        if (c.is_whitespace() || matches!(c, ',' | ';' | '&')) && field_follows(chars, e + 1) {
            return e;
        }
        e += 1;
    }
    e
}

/// After optional spaces at `i`: a field name and `=` or `:` (not `://`), or a quoted JSON key.
fn field_follows(chars: &[char], mut i: usize) -> bool {
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i += quote_at(chars, i);
    let start = i;
    if !chars
        .get(i)
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
    {
        return false;
    }
    while i < chars.len() && is_field_char(chars[i]) {
        i += 1;
    }
    if i == start {
        return false;
    }
    i += quote_at(chars, i);
    while i < chars.len() && chars[i] == ' ' {
        i += 1;
    }
    match chars.get(i) {
        Some('=') => true,
        Some(':') => chars.get(i + 1) != Some(&'/'),
        _ => false,
    }
}

/// `Bearer <token>`, `Basic <token>`, `Token <token>`: the token left out.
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
        let word = part.trim_matches(|c: char| !c.is_ascii_alphabetic());
        let p = word.to_ascii_lowercase();
        // `Token abc` (the header's scheme is capitalised); "the token expired" is not one.
        skip = AUTH_SCHEMES.contains(&p.as_str()) || word == "Token";
    }
    out
}

fn is_delim(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '`' | '\\'
        )
}

/// Word by word: links, email addresses, host names, addresses, secrets, home directories, file
/// names, people's names.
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
    if is_user_at_host(word) {
        return "[user@host]".into();
    }
    if lower.contains(".ts.net") || lower.contains(".beta.tailscale.net") {
        return "[tailnet name]".into();
    }
    if local_host(&lower) {
        return "[host name]".into();
    }
    let word = ipv4(word);
    let word = ipv6(&word);
    if base64_run(&word) {
        return LEFT_OUT.into();
    }
    let word = secrets(&word);
    let word = home_dirs(&word);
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

/// `alex@nas`, `root@box:22`: a user at a host (a version such as `crate@1.2` is not one).
fn is_user_at_host(word: &str) -> bool {
    let Some((local, host)) = word.split_once('@') else {
        return false;
    };
    let local = local.rsplit(['=', ':', '/']).next().unwrap_or(local);
    !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '%'))
        && host.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

/// A host name on a home network: `nas.lan`, `printer.local`, `box.home.arpa`.
fn local_host(lower: &str) -> bool {
    LOCAL_SUFFIXES.iter().any(|suffix| {
        lower.match_indices(suffix).any(|(at, _)| {
            let before = lower[..at].chars().next_back();
            let after = lower[at + suffix.len()..].chars().next();
            before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-')
                && after.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '-')
        })
    })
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

/// A base64 run with `/` in it (`q9Zr/Xk2+...==`): 24 or more base64 characters with no `.`,
/// and a `/`-separated part of 10 or more that mixes upper case, lower case and digits (a path's
/// parts are words).
fn base64_run(word: &str) -> bool {
    let w = word.trim_matches(|c: char| matches!(c, ':' | '=' | ',' | '.'));
    let b64 = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-');
    w.len() >= LONG_RUN
        && w.contains('/')
        && w.chars().all(b64)
        && w.split('/').any(|p| {
            p.len() >= 10
                && p.chars().any(|c| c.is_ascii_uppercase())
                && p.chars().any(|c| c.is_ascii_lowercase())
                && p.chars().any(|c| c.is_ascii_digit())
        })
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '_' | '-' | '=' | '.' | '~')
}

/// A setup code (`ABCDE-FGH23`; secret.rs's alphabet is upper case and digits), typed in any
/// case, with or without the dash.
fn setup_code(t: &str) -> bool {
    let code_char = |c: char| c.is_ascii_alphanumeric();
    let parts: Vec<&str> = t.split('-').collect();
    let mixed = |s: &str| {
        s.chars().any(|c| c.is_ascii_digit())
            || s.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    };
    match parts.as_slice() {
        [a, b] => {
            a.len() == 5 && b.len() == 5 && t.chars().all(|c| code_char(c) || c == '-') && mixed(t)
        }
        [one] => {
            one.len() == 10
                && one.chars().all(code_char)
                && one.chars().any(|c| c.is_ascii_digit())
                && one.chars().any(|c| c.is_ascii_alphabetic())
        }
        _ => false,
    }
}

/// Known token prefixes, setup codes, and any long run that mixes letters and digits (keys,
/// hashes, ids).
fn secrets(word: &str) -> String {
    let mut out = String::new();
    // Pieces between `/`, `:`, `=` and `@` are judged one by one.
    let mut piece = String::new();
    let judge = |piece: &mut String, out: &mut String| {
        if piece.is_empty() {
            return;
        }
        let t: &str = piece;
        let bare = t.trim_end_matches(['.', ',', '!', '?']);
        let prefixed = TOKEN_PREFIXES
            .iter()
            .any(|p| t.starts_with(p) && t.len() >= p.len() + 8);
        let long = t.chars().filter(|c| is_token_char(*c)).count() >= LONG_RUN
            && t.chars().all(is_token_char)
            && t.chars().any(|c| c.is_ascii_digit())
            && t.chars().any(|c| c.is_ascii_alphabetic());
        if prefixed || long || setup_code(bare) {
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

/// `/home/alex/...` → `/home/[user]/...` (the part after a home directory is a user's name).
fn home_dirs(word: &str) -> String {
    let mut out = word.to_string();
    for dir in HOME_DIRS {
        let mut from = 0;
        while let Some(at) = out[from..].find(dir).map(|a| a + from) {
            let start = at + dir.len();
            let end = out[start..].find('/').map_or(out.len(), |e| start + e);
            if end > start && &out[start..end] != "[user]" {
                out.replace_range(start..end, "[user]");
            }
            from = start + "[user]".len().min(out.len() - start);
        }
    }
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
