use tracing_subscriber::layer::SubscriberExt;

use super::*;

const NAMES: [&str; 3] = ["alex", "Ben", "jo"];

fn names() -> Vec<String> {
    NAMES.iter().map(|s| s.to_string()).collect()
}

fn r(line: &str) -> String {
    redact(line, &names())
}

/// None of `secrets` survives in `line` after redaction.
fn gone(line: &str, secrets: &[&str]) {
    let out = r(line);
    for s in secrets {
        assert!(!out.contains(s), "{s:?} left in {out:?} (from {line:?})");
    }
}

/// The events logged in `f`, as the server's layer records them.
fn capture(f: impl FnOnce()) -> Vec<Captured> {
    let tail: &'static LogTail = Box::leak(Box::new(LogTail::new()));
    let sub = tracing_subscriber::registry().with(tail.layer());
    tracing::subscriber::with_default(sub, f);
    tail.events()
}

/// The copied log text for `events`.
fn copied(events: &[Captured], shipped: &dyn Fn(&[&str]) -> Vec<bool>) -> String {
    text(&[], &log_lines(events, shipped), &names()).join("\n")
}

/// The worst case for the second pass: every message taken for fixed text.
fn all_shipped(m: &[&str]) -> Vec<bool> {
    vec![true; m.len()]
}

fn none_shipped(m: &[&str]) -> Vec<bool> {
    vec![false; m.len()]
}

// --- The first pass: the layer --------------------------------------------------------------

#[test]
fn only_warnings_and_errors_are_kept() {
    let ev = capture(|| {
        tracing::info!("an info line");
        tracing::debug!("a debug line");
        tracing::warn!("a warning");
        tracing::error!("an error");
    });
    assert_eq!(ev.len(), 2);
    assert_eq!(ev[0].level, Level::WARN);
    assert_eq!(ev[1].level, Level::ERROR);
    assert!(ev[0].target.starts_with("melissa_web::diagnostics"));
}

#[test]
fn only_allowed_fields_keep_their_values() {
    let ev = capture(|| {
        tracing::warn!(
            status = 503,
            elapsed_ms = 1234_u64,
            exit_code = -1,
            attempt = 3,
            state = "not_ready",
            ratio_count = 0.5,
            available = false,
            code = 482_913,
            key_count = 3,
            user_state = "alex",
            name = "alex",
            path = "/home/alex",
            "x"
        );
    });
    let f: HashMap<&str, Option<&str>> = ev[0]
        .fields
        .iter()
        .map(|(k, v)| (*k, v.as_deref()))
        .collect();
    assert_eq!(f["status"], Some("503"));
    assert_eq!(f["elapsed_ms"], Some("1234"));
    assert_eq!(f["exit_code"], Some("-1"));
    assert_eq!(f["attempt"], Some("3"));
    assert_eq!(f["state"], Some("not_ready"));
    assert_eq!(f["ratio_count"], Some("0.5"));
    assert_eq!(f["available"], Some("false"));
    // A bare `code` is a sign-in code; a denied part wins over an allowed one.
    for k in ["code", "key_count", "user_state", "name", "path"] {
        assert_eq!(f[k], None, "{k}");
    }
}

#[test]
fn allowed_values_are_numbers_durations_and_short_words() {
    for ok in [
        "0",
        "12",
        "-3",
        "0.25",
        "15ms",
        "1.5s",
        "2m",
        "300µs",
        "ready",
        "not-found",
        "true",
    ] {
        assert!(safe_value(ok).is_some(), "{ok}");
    }
    for bad in [
        "",
        "Ready",
        "hello world",
        "nas.lan",
        "203.0.113.5",
        "1.",
        "-5s",
        "a/b",
        "alex@nas",
        "ABCDE-FGH23",
        "x".repeat(33).as_str(),
        "1".repeat(21).as_str(),
    ] {
        assert!(safe_value(bad).is_none(), "{bad}");
    }
}

/// A value whose Debug must never run (it would be a secret's text).
struct Boom;
impl fmt::Debug for Boom {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("a field that isn't allowed was formatted");
    }
}
impl fmt::Display for Boom {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("a field that isn't allowed was formatted");
    }
}

#[test]
fn values_of_other_fields_are_never_formatted() {
    let ev = capture(|| {
        tracing::warn!(secret = ?Boom, detail = %Boom, "x");
        let e = std::io::Error::other("open /home/alex/x failed");
        tracing::error!(error = &e as &dyn std::error::Error, status = 1, "y");
    });
    assert_eq!(ev[0].fields, vec![("secret", None), ("detail", None)]);
    assert_eq!(
        ev[1].fields,
        vec![("error", None), ("status", Some("1".into()))]
    );
}

#[test]
fn many_fields_are_counted() {
    let ev = capture(|| {
        tracing::warn!(
            a = 1,
            b = 2,
            c = 3,
            d = 4,
            e = 5,
            f = 6,
            g = 7,
            h = 8,
            i = 9,
            j = 10,
            k = 11,
            l = 12,
            m = 13,
            n = 14,
            "x"
        );
    });
    assert_eq!(ev[0].fields.len(), MAX_FIELDS);
    assert_eq!(ev[0].more_fields, 2);
    assert!(copied(&ev, &none_shipped).contains("(+2 more fields)"));
}

#[test]
fn a_message_stays_only_when_it_ships_in_the_executable() {
    let secret = format!("unlock with {}", u64::from(std::process::id()) * 7919 + 13);
    let ev = capture(|| {
        tracing::warn!("a fixed message from the diagnostics tests");
        tracing::warn!("filled in: {secret}");
        tracing::warn!("{}", "a".repeat(MESSAGE_CHARS + 1));
    });
    let out = copied(&ev, &shipped);
    assert!(
        out.contains(": a fixed message from the diagnostics tests"),
        "{out}"
    );
    assert!(!out.contains("unlock with"), "{out}");
    assert_eq!(out.matches(MESSAGE_LEFT_OUT).count(), 2, "{out}");
    // Remembered: the second ask doesn't read the file again (and agrees).
    assert_eq!(
        shipped(&["a fixed message from the diagnostics tests", &secret]),
        vec![true, false]
    );
}

#[test]
fn other_crates_messages_are_left_out() {
    let ev = capture(|| {
        tracing::warn!(target: "hyper::proto", "connection reset");
    });
    assert!(ev[0].message.is_none());
    let out = copied(&ev, &all_shipped);
    assert!(out.contains("hyper::proto: [message left out]"), "{out}");
}

#[test]
fn a_line_reads_well() {
    let mut ev = capture(|| tracing::warn!(status = 503, attempt = 2, "app check failed"));
    ev[0].at = 1_764_326_462;
    let out = copied(&ev, &all_shipped);
    assert!(
        out.ends_with(
            "2025-11-28T10:41:02Z WARN melissa_web::diagnostics::tests: app check failed status=503 attempt=2"
        ),
        "{out}"
    );
}

#[test]
fn the_tail_keeps_the_last_events() {
    let ev = capture(|| {
        for n in 0..(LOG_LINES + 5) {
            tracing::warn!(count = n, "line");
        }
    });
    assert_eq!(ev.len(), LOG_LINES);
    assert_eq!(ev[0].fields[0].1.as_deref(), Some("5"));
}

// --- The review's attack strings: through both passes ---------------------------------------

/// Every shape the review found leaking, and the secret in it.
const ATTACKS: &[(&str, &[&str])] = &[
    // Escaped JSON inside a quoted value.
    (
        r#"upstream said detail="{\"user\":\"x\",\"password\":\"Zebra-Quartz-77\"}" status=400"#,
        &["Zebra-Quartz-77", "Zebra"],
    ),
    (
        r#"{"config":"{\"api_key\":\"kq-Secret-Value-9\"}"}"#,
        &["kq-Secret-Value-9", "Secret-Value"],
    ),
    // A multi-word unquoted value.
    (
        "login failed password=correct horse battery staple user=x",
        &["correct", "horse", "battery", "staple"],
    ),
    (
        "passphrase: correct horse battery staple",
        &["horse", "battery", "staple"],
    ),
    // Authorization: Token ...
    ("Authorization: Token 9f1c2e7a5bd4 sent", &["9f1c2e7a5bd4"]),
    ("authorization: token plainword", &["plainword"]),
    // base64 with `/` in it.
    (
        "blob q9Zr/Xk2+T7bWm/1aQpL0sN4vY8cE3hJ6uRf== end",
        &["Xk2+T7bWm", "1aQpL0sN4vY8", "q9Zr/"],
    ),
    // Usernames in paths and in `path=` fields.
    (
        "opened /home/alicejones/Documents/plan and /var/home/alicejones/x",
        &["alicejones"],
    ),
    ("path=/srv/alicejones/notes", &["alicejones"]),
    (
        "socket_path=alicejones/run cwd=/Users/alicejones",
        &["alicejones"],
    ),
    // Home-network host names.
    ("reached kitchen-nas.lan:445", &["kitchen-nas"]),
    ("printer office-printer.local:631", &["office-printer"]),
    ("dns jones-box.home.arpa.", &["jones-box"]),
    // user@host.
    (
        "ssh alicejones@kitchen-nas failed",
        &["alicejones", "kitchen-nas"],
    ),
    ("as root@backupbox", &["backupbox"]),
    // The setup code format.
    ("claim with ABCDE-FGH23 now", &["ABCDE", "FGH23"]),
    ("typed ab3de-fgh2k", &["ab3de", "fgh2k"]),
    ("normalized ABCDEFGH23", &["ABCDEFGH23"]),
];

#[test]
fn the_attack_strings_lose_their_secrets_in_the_second_pass() {
    for (line, secrets) in ATTACKS {
        gone(line, secrets);
    }
}

#[test]
fn the_attack_strings_lose_their_secrets_in_the_copy() {
    for (line, secrets) in ATTACKS {
        let ev = capture(|| {
            tracing::warn!(detail = %line, status = %line, reason = ?line, "{line}");
        });
        // Even when the message is taken for fixed text, and when it is (rightly) not.
        for shipped in [&all_shipped as &dyn Fn(&[&str]) -> Vec<bool>, &shipped] {
            let out = copied(&ev, shipped);
            for s in *secrets {
                assert!(!out.contains(s), "{s:?} left in {out:?}");
            }
        }
        // The fields never carry them, whatever the message does.
        assert!(ev[0].fields.iter().all(|(_, v)| v.is_none()), "{line}");
    }
}

#[test]
fn a_secret_at_the_cut_is_redacted_before_cutting() {
    // The secret straddles the line limit: cutting first would leave `password=Zeb`, which no
    // longer looks like a field.
    let line = format!("{}password=Zebra-Quartz-77 more", "word ".repeat(78));
    let out = r(&line);
    assert!(!out.contains("Zeb"), "{out}");
    assert!(out.chars().count() <= OUT_CHARS, "{}", out.chars().count());
    // Through the layer too, with a message as long as a fixed one can be.
    let long = format!("{}token=Zebra-Quartz-77", "w ".repeat(90));
    let ev = capture(|| tracing::warn!("{long}"));
    assert!(!copied(&ev, &all_shipped).contains("Zebra"));
}

#[test]
fn lines_are_cut_at_a_words_end() {
    let line = format!("start {} end", "abcdefg ".repeat(80));
    let out = r(&line);
    assert!(out.ends_with(" …"), "{out}");
    assert!(out.chars().count() <= OUT_CHARS);
    // Every word before the cut is whole.
    assert!(out
        .trim_end_matches(" …")
        .split(' ')
        .skip(1)
        .all(|w| w == "abcdefg"));
    // One word longer than the limit is dropped, not cut.
    assert_eq!(cut_words(&"x".repeat(OUT_CHARS + 5), OUT_CHARS), "…");
    assert_eq!(cut_words("short line", OUT_CHARS), "short line");
}

// --- The second pass: the redactor ----------------------------------------------------------

#[test]
fn plain_lines_stay_readable() {
    let line =
        "2026-11-28T10:41:07Z WARN melissa_web::settings: tool device_info failed status=500";
    assert_eq!(r(line), line);
    assert_eq!(
        r("exit_code=1 status=500 tokens_in=12"),
        "exit_code=1 status=500 tokens_in=12"
    );
    assert_eq!(r("version 26.11.3 ready"), "version 26.11.3 ready");
    assert_eq!(
        r("listening on 127.0.0.1:8080"),
        "listening on 127.0.0.1:8080"
    );
    assert_eq!(
        r("bound [::1]:8080 and 0.0.0.0:7383"),
        "bound [::1]:8080 and 0.0.0.0:7383"
    );
    assert_eq!(r("the token expired"), "the token expired");
    assert_eq!(r("dir ~/.local/share"), "dir ~/.local/share");
    assert_eq!(r("build-index done"), "build-index done");
    assert_eq!(r("melissa-web@0.0.2"), "melissa-web@0.0.2");
}

#[test]
fn secrets_in_fields_are_left_out() {
    gone("login password=hunter2hunter2 user=x", &["hunter2hunter2"]);
    gone(
        r#"{"api_key":"abc123","token": "t0k3n"}"#,
        &["abc123", "t0k3n"],
    );
    gone("X-Auth-Token: s3cr3tvalue next", &["s3cr3tvalue"]);
    gone("session_id=deadbeef; Path=/", &["deadbeef"]);
    gone(
        r#"secret="with \"escaped\" quotes inside""#,
        &["escaped", "inside"],
    );
    gone("client_secret='single quoted value'", &["single", "quoted"]);
    gone("code=482913 accepted", &["482913"]);
    gone("PASSWORD=Upper", &["Upper"]);
    gone(r#"cookie="__Host-melissa_session=abcdef""#, &["abcdef"]);
    // A value that never closes runs to the end of the line.
    gone(r#"password="never closed and long"#, &["never", "closed"]);
    assert!(r("password=x").contains("password=[left out]"));
    // A multi-word value stops at the next field.
    assert_eq!(
        r("password=a b c status=500"),
        "password=[left out] status=500"
    );
}

#[test]
fn tokens_without_a_field_name_are_left_out() {
    gone("Authorization: Bearer abc.def.ghi rest", &["abc.def.ghi"]);
    gone("using tskey-auth-kAbCdEf1234CNTRL now", &["kAbCdEf1234"]);
    gone("sk-ant-api03-AAAABBBBCCCC", &["AAAABBBBCCCC"]);
    gone(
        "ghp_0123456789abcdefABCDEF0123456789abcd",
        &["0123456789abcdef"],
    );
    gone(
        "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig",
        &["eyJhbGci"],
    );
    gone(
        "key in base64 dGhpcyBpcyBhIHNlY3JldCB2YWx1ZSAxMjM0NQ== end",
        &["dGhpcyBpcyBh"],
    );
    gone(
        "sha256 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        &["9f86d081884c"],
    );
    // Hidden behind a path separator or in a query string.
    gone("/api/x/AbCdEf0123456789AbCdEf0123/y", &["AbCdEf0123456789"]);
    gone(
        "PEM -----BEGIN OPENSSH PRIVATE KEY----- b3BlbnNzaC1rZXk",
        &["b3BlbnNzaC1rZXk"],
    );
    assert_eq!(r("-----BEGIN PRIVATE KEY-----"), "[left out: key material]");
}

#[test]
fn links_and_email_addresses_are_left_out() {
    gone(
        "open https://login.example.com/a?code=1234567 to sign in",
        &["login.example.com", "1234567"],
    );
    gone(
        "invite http://192.0.2.7:8080/invite/abc",
        &["192.0.2.7", "invite/abc"],
    );
    gone("see www.example.com/page", &["example.com"]);
    gone(
        "mail alex.smith+tag@example.org, ok",
        &["alex.smith", "example.org"],
    );
    gone("from=<person@example.co.uk>", &["person@", "example.co.uk"]);
    gone("mailto:someone@example.com", &["someone"]);
    gone("a@b is short", &["a@b"]);
}

#[test]
fn addresses_and_host_names_are_left_out() {
    gone(
        "peer 192.0.2.44:41641 via 100.64.0.12",
        &["192.0.2.44", "100.64.0.12"],
    );
    gone("addr=203.0.113.9,", &["203.0.113.9"]);
    gone("v6 2001:db8::1 and fe80::1%eth0", &["2001:db8", "fe80"]);
    gone(
        "full 2001:0db8:85a3:0000:0000:8a2e:0370:7334",
        &["85a3", "7334"],
    );
    gone("mac 52:54:00:12:34:56", &["52:54:00:12:34:56"]);
    gone(
        "serving melissa-box.tail1234.ts.net",
        &["tail1234", "melissa-box.tail"],
    );
    gone(
        r#"dns="melissa-box.example-tailnet.ts.net.""#,
        &["example-tailnet"],
    );
    gone("smb://nas.internal/share", &["nas.internal"]);
    // Not addresses: times, versions, longer dotted runs.
    assert!(r("at 10:41:02").contains("10:41:02"));
    assert!(r("1.2.3.4.5").contains("1.2.3.4.5"));
    assert!(r("999.1.1.1").contains("999.1.1.1"));
}

#[test]
fn file_names_and_people_are_left_out() {
    gone(
        "saved /var/lib/melissa/files/lead/tax-return-2025.pdf",
        &["tax-return"],
    );
    gone("read ~/notes.txt:", &["notes.txt"]);
    assert!(r("open /run/melissa-update/status.json").contains("/run/melissa-update/[file]"));
    assert!(r("dir /var/lib/rancher").contains("/var/lib/rancher"));
    assert_eq!(r("in /home/someone/x"), "in /home/[user]/x");
    gone("sign-in ok for alex", &["alex"]);
    gone("ALEX and ben: hi", &["ALEX", "ben"]);
    // Whole words only, and names under 3 characters are kept (too many false hits).
    assert!(r("alexander joined").contains("alexander"));
    assert!(r("jo left").contains("jo left"));
}

#[test]
fn chat_text_in_fields_is_left_out() {
    gone(r#"turn prompt="my bank pin is 1234" done"#, &["bank"]);
    gone(r#"text="hello there, call me""#, &["hello", "call me"]);
    gone(r#"reply_text="sure thing""#, &["sure thing"]);
    gone(r#"{"content":"private words"}"#, &["private words"]);
    gone("text=unquoted words here", &["words", "here"]);
}

#[test]
fn control_characters_and_colour_codes_are_removed() {
    let out = r("\u{1b}[2m10:41\u{1b}[0m \u{1b}[32mINFO\u{1b}[0m ok\u{7}");
    assert_eq!(out, "10:41 INFO ok");
    // A secret split by colour codes is still one run.
    gone(
        "\u{1b}[1mtoken\u{1b}[0m=\u{1b}[3mvalue123\u{1b}[0m",
        &["value123"],
    );
}

#[test]
fn unicode_is_safe() {
    let uni = "Ünïcödé 🐝 İstanbul ß password=ẞecret";
    let out = r(uni);
    assert!(
        out.starts_with("Ünïcödé 🐝 İstanbul ß") && !out.contains("ecret"),
        "{out}"
    );
    // Names with characters whose lower case is longer don't panic.
    let out = redact("İİİ and alex", &["i̇i̇i̇".into(), "alex".into()]);
    assert!(out.contains("[person]"));
    // Cutting never splits a character.
    let long = "🐝 ".repeat(OUT_CHARS);
    assert!(cut_words(&long, OUT_CHARS).ends_with('…'));
}

#[test]
fn the_text_redacts_facts_and_log_alike() {
    let out = text(
        &["Melissa 26.11.3 · reached at melissa-box.tail9.ts.net".into()],
        &["10:41 sign-in ok for alex from 192.0.2.5".into()],
        &["alex".into()],
    );
    assert_eq!(out[0], "Melissa 26.11.3 · reached at [tailnet name]");
    assert_eq!(
        out[1],
        "--- last 1 warnings and errors (fixed fields only) ---"
    );
    assert_eq!(out[2], "10:41 sign-in ok for [person] from [address]");
}
