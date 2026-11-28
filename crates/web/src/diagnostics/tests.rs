use super::*;

fn r(line: &str) -> String {
    redact(
        line,
        &["alex".to_string(), "Ben".to_string(), "jo".to_string()],
    )
}

/// None of `secrets` survives in `line` after redaction.
fn gone(line: &str, secrets: &[&str]) {
    let out = r(line);
    for s in secrets {
        assert!(!out.contains(s), "{s:?} left in {out:?} (from {line:?})");
    }
}

#[test]
fn plain_lines_stay_readable() {
    let line = "2026-11-28T10:41:07Z  INFO melissa_web::settings: tool device_info ok in 12 ms";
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
    assert!(r("a@b is not an address").contains("a@b"));
}

#[test]
fn addresses_and_tailnet_names_are_left_out() {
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
}

#[test]
fn control_characters_and_colour_codes_are_removed() {
    let out = r("\u{1b}[2m10:41\u{1b}[0m \u{1b}[32mINFO\u{1b}[0m ok\u{7}\r");
    assert_eq!(out, "10:41 INFO ok");
    // A secret split by colour codes is still one run.
    gone(
        "\u{1b}[1mtoken\u{1b}[0m=\u{1b}[3mvalue123\u{1b}[0m",
        &["value123"],
    );
}

#[test]
fn long_lines_are_cut_and_unicode_is_safe() {
    let long = format!("start {} end", "word ".repeat(200));
    let out = r(&long);
    assert!(out.chars().count() <= OUT_CHARS + 1 && out.ends_with('…'));
    let uni = "Ünïcödé 🐝 İstanbul ß password=ẞecret";
    let out = r(uni);
    assert!(
        out.starts_with("Ünïcödé 🐝 İstanbul ß") && !out.contains("ecret"),
        "{out}"
    );
    // Names with characters whose lower case is longer don't panic.
    let out = redact("İİİ and alex", &["i̇i̇i̇".into(), "alex".into()]);
    assert!(out.contains("[person]"));
}

#[test]
fn the_tail_keeps_the_last_lines() {
    let tail: &'static LogTail = Box::leak(Box::new(LogTail::new()));
    let mut w = tail.writer();
    for n in 0..(LOG_LINES + 5) {
        std::io::Write::write_all(&mut w, format!("\u{1b}[32mline {n}\u{1b}[0m\n").as_bytes())
            .unwrap();
    }
    std::io::Write::write_all(&mut w, b"two\nlines\n\n").unwrap();
    let lines = tail.lines();
    assert_eq!(lines.len(), LOG_LINES);
    assert_eq!(lines.last().map(String::as_str), Some("lines"));
    assert!(lines.iter().all(|l| !l.contains('\u{1b}')));
    assert!(!lines.iter().any(|l| l == "line 0"));
}

#[test]
fn the_text_redacts_facts_and_log_alike() {
    let out = text(
        &["Melissa 26.11.3 · reached at melissa-box.tail9.ts.net".into()],
        &["10:41 sign-in ok for alex from 192.0.2.5".into()],
        &["alex".into()],
    );
    assert_eq!(out[0], "Melissa 26.11.3 · reached at [tailnet name]");
    assert_eq!(out[1], "--- last 1 log lines ---");
    assert_eq!(out[2], "10:41 sign-in ok for [person] from [address]");
}
