//! Credential detection and masking. Token-shaped values are built at runtime from stored parts, so the repository
//! holds no literal credential.
use corfedo_indexer::credentials::*;
mod support;

const ALNUM: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Deterministic pseudo-random text over an alphabet.
fn random(alphabet: &str, n: usize, seed: u64) -> String {
    let bytes = alphabet.as_bytes();
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..n)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            bytes[(state >> 33) as usize % bytes.len()] as char
        })
        .collect()
}

fn key() -> FingerprintKey {
    FingerprintKey::new([7; 32])
}

fn scan(text: &str, mask: bool) -> (String, Vec<Detection>) {
    let mut bytes = text.as_bytes().to_vec();
    let mut found = Vec::new();
    Credentials::get().scan(&mut bytes, mask, &key(), &mut found);
    (String::from_utf8(bytes).unwrap(), found)
}

fn masked(text: &str) -> String {
    let (out, _) = scan(text, true);
    assert_eq!(out.len(), text.len(), "masking keeps the length: {text}");
    let (again, found) = scan(&out, true);
    assert_eq!(again, out, "masked text is stable");
    assert!(found.is_empty(), "masked text has no detections: {out}");
    out
}

fn stars(n: usize) -> String {
    "*".repeat(n)
}

fn github() -> String {
    format!("{}{}", "gh", "p_") + &random(ALNUM, 36, 1)
}

#[test]
fn tokens_are_masked_after_their_public_prefix_in_every_context() {
    let token = github();
    let hidden = format!("ghp_{}", stars(36));
    for (input, expected) in [
        (format!("TOKEN={token}\n"), format!("TOKEN={hidden}\n")),
        (
            format!("{{\"token\": \"{token}\"}}"),
            format!("{{\"token\": \"{hidden}\"}}"),
        ),
        (
            format!("export GITHUB_TOKEN={token}"),
            format!("export GITHUB_TOKEN={hidden}"),
        ),
        (format!("token: {token}"), format!("token: {hidden}")),
        (
            format!("--token={token} --x"),
            format!("--token={hidden} --x"),
        ),
        (
            format!("\"\\\"{token}\\\"\""),
            format!("\"\\\"{hidden}\\\"\""),
        ),
        (
            format!("https://x/?access_token={token}&a=1"),
            format!("https://x/?access_token={hidden}&a=1"),
        ),
        (format!("{token} {token}"), format!("{hidden} {hidden}")),
        (format!("{token}abcde"), format!("ghp_{}", stars(41))),
    ] {
        assert_eq!(masked(&input), expected);
    }
}

#[test]
fn short_runs_and_anchors_inside_identifiers_stay() {
    let body = random(ALNUM, 36, 2);
    for input in [
        "ghp_abc123".to_string(),
        "ghp_".into(),
        format!("xghp_{body}"),
        format!("to_hf_{body}"),
        "fn main() { println!(\"hello\"); }".into(),
    ] {
        assert_eq!(masked(&input), input);
    }
}

#[test]
fn made_up_values_stay_visible_and_are_not_recorded() {
    for input in [
        format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789"),
        format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE"),
        format!("{}{}", "ghp_", "x".repeat(36)),
        format!("{}{}", "ghp_", "aBcDaBcDaBcDaBcDaBcDaBcDaBcDaBcDaBcD"),
        format!("{}{}", "sk_live_", "placeholder000000000000000"),
    ] {
        let (out, found) = scan(&input, true);
        assert_eq!(out, input);
        assert!(found.is_empty(), "{input}");
    }
    let hex = "0123456789abcdef";
    assert!(made_up(
        format!("{}{}", "0123456789", random(hex, 54, 3)).as_bytes()
    ));
    assert!(!made_up(
        format!("{}{}", "01234567", random(hex, 56, 3)).as_bytes()
    ));
    assert!(!made_up(random(ALNUM, 36, 4).as_bytes()));
}

#[test]
fn vendor_formats_mask_their_variable_part() {
    let dash = format!("{ALNUM}_-");
    let anthropic = format!("{}{}AA", "sk-ant-api03-", random(&dash, 93, 5));
    assert_eq!(
        masked(&format!("ANTHROPIC_API_KEY={anthropic}")),
        format!("ANTHROPIC_API_KEY=sk-ant-api03-{}", stars(95))
    );
    let openai = format!(
        "{}{}{}{}",
        "sk-proj-",
        random(&dash, 40, 6),
        "T3BlbkFJ",
        random(&dash, 40, 7)
    );
    assert_eq!(
        masked(&format!("key = \"{openai}\"")),
        format!("key = \"{}\"", stars(openai.len()))
    );
    let aws = format!(
        "{}{}",
        "AKIA",
        random("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567", 16, 8)
    );
    assert_eq!(masked(&format!("{aws}\n")), format!("AKIA{}\n", stars(16)));
    let telegram = format!(
        "{}{}{}",
        random("0123456789", 9, 14),
        ":AA",
        random(&dash, 33, 9)
    );
    assert_eq!(
        masked(&format!(
            "https://api.telegram.org/bot{telegram}/sendMessage"
        )),
        format!(
            "https://api.telegram.org/bot{}/sendMessage",
            stars(telegram.len())
        )
    );
    let terraform = format!(
        "{}{}{}",
        random(ALNUM, 14, 10),
        ".atlasv1.",
        random(ALNUM, 64, 11)
    );
    assert_eq!(
        masked(&format!("token = \"{terraform}\"")),
        format!("token = \"{}\"", stars(terraform.len()))
    );
    let jwt = format!(
        "{}.{}.{}",
        random(&dash, 36, 15),
        random(&dash, 200, 16),
        random(&dash, 86, 17)
    );
    let installation = format!("{}{}_{jwt}", "gh", "s_123456");
    assert_eq!(
        masked(&format!("GH_TOKEN={installation}\n")),
        format!("GH_TOKEN=ghs_{}\n", stars(installation.len() - 4))
    );
    let service = format!("{}{}", "dp.st.", random(ALNUM, 43, 18));
    let configured = format!("{}{}", "dp.st.dev.", random(ALNUM, 43, 19));
    assert_eq!(
        masked(&format!("{service} {configured}")),
        format!("dp.st.{} dp.st.{}", stars(43), stars(47))
    );
    let runner = format!("{}{}", "glrtr-", random(ALNUM, 20, 20));
    assert_eq!(masked(&runner), format!("glrtr-{}", stars(20)));
    let webhook = format!("T0000/B0000/{}", random(ALNUM, 24, 12));
    assert_eq!(
        masked(&format!("{}{webhook}", "https://hooks.slack.com/services/")),
        format!("https://hooks.slack.com/services/{}", stars(webhook.len()))
    );
}

#[test]
fn uppercase_runs_longer_than_an_aws_key_id_stay() {
    let run = format!(
        "{}{}",
        "ACCA",
        random("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567", 30, 13)
    );
    assert_eq!(masked(&run), run);
}

#[test]
fn url_passwords_are_masked_and_placeholders_stay() {
    assert_eq!(
        masked("postgres://app:s3cr3t-pass@db:5432/x"),
        format!("postgres://app:{}@db:5432/x", stars(11))
    );
    for input in [
        "http://localhost:8080/x and https://user@host/",
        "redis://cache:6379",
        "postgres://${DB_USER}:${DB_PASS}@db/x and redis://:$REDIS_PASSWORD@cache",
        "amqp://guest:{{ .pass }}@mq/ and smtp://u:<password>@mail",
        "https://user:********@example.com/",
    ] {
        assert_eq!(masked(input), input);
    }
    let (_, found) = scan("redis://:hunter2hunter@cache", true);
    assert_eq!(found[0].rule, "url-password");
    assert_eq!(found[0].hint, "…");
}

#[test]
fn url_passwords_follow_the_url_grammar() {
    for (input, password) in [
        ("git+https://u:pa%3Ass@host/x", "pa%3Ass"),
        ("https://u:p:w!$&()*+,;=~@host/x", "p:w!$&()*+,;=~"),
        ("mysql://u:secret@[::1]:3306/db", "secret"),
        ("'amqp://guest:hunter2x@mq'", "hunter2x"),
        ("(see https://u:secret@host.example)", "secret"),
        // Clients take the last `@` of the authority.
        ("http://user:p@ssw0rd@localhost:9999/", "p@ssw0rd"),
        // IRIs: non-ASCII user information and hosts.
        (
            "irc://àlex:pässwört@àlex.рф.example.com:6667/foo",
            "pässwört",
        ),
        // Template placeholders for the scheme or the host.
        ("format!(\"http://user:urlpass@{}\", addr)", "urlpass"),
        ("$\"{uri.Scheme}://user:pass@{uri.Authority}/1\"", "pass"),
        ("\"postgres://app:secret@%s:%d/db\"", "secret"),
        ("postgres://app:secret@${DB_HOST}/db", "secret"),
        // Code around the URL, and a host joined to the string literal.
        ("connect('postgres://u:secret@localhost:5432')", "secret"),
        ("Dsn('postgres://u:secret@localhost:5432').path", "secret"),
        ("\"ftp://u:secret@\" + host", "secret"),
        // An escaped `@` in a Perl or shell string.
        ("'http://admin:hunter2\\@power/outlet'", "hunter2"),
    ] {
        let start = input.find(password).unwrap();
        let expected = format!(
            "{}{}{}",
            &input[..start],
            stars(password.len()),
            &input[start + password.len()..]
        );
        assert_eq!(masked(input), expected, "{input}");
    }
    // Text with `://`, `:` and `@` that is not URL user information stays.
    for input in [
        "docker://image[:tag][@digest]",
        "oci://repo/name:tag@sha256:0123",
        "http://&a:foo(b]c@d:2/",
        "https://u:pa%zzss@host/x",
        "https://u:pass@[host/x",
        "https://u:pass@host]/x",
        "https://u:pass@host:80x/x",
        "https://u:pass@/x",
        "://u:pass@host and 1://u:pass@host",
        "https://u:%(pass)s@host",
        "https://u:pass^word@host",
    ] {
        assert_eq!(masked(input), input, "{input}");
    }
}

fn body(lines: usize, seed: u64) -> Vec<String> {
    (0..lines)
        .map(|i| random(&format!("{ALNUM}+/"), 64, seed + i as u64))
        .collect()
}

fn header(kind: &str) -> String {
    format!("-----{} {kind}-----", "BEGIN")
}

fn footer(kind: &str) -> String {
    format!("-----{} {kind}-----", "END")
}

#[test]
fn private_key_body_lines_are_masked_and_structure_stays() {
    let lines = body(5, 20);
    let rsa = "RSA PRIVATE KEY";
    let input = format!(
        "a\n{}\n{}\n{}\nb",
        header(rsa),
        lines.join("\n"),
        footer(rsa)
    );
    let expected = format!(
        "a\n{}\n{}\n{}\nb",
        header(rsa),
        vec![stars(64); 5].join("\n"),
        footer(rsa)
    );
    assert_eq!(masked(&input), expected);

    let crlf = format!(
        "{}\r\nAAAA\r\nBBBB\r\n{}",
        header("PRIVATE KEY"),
        footer("PRIVATE KEY")
    );
    assert_eq!(
        masked(&crlf),
        format!(
            "{}\r\n****\r\n****\r\n{}",
            header("PRIVATE KEY"),
            footer("PRIVATE KEY")
        )
    );

    let json_body = format!("MIIEv{}", random(ALNUM, 40, 21));
    let json = format!(
        "\"private_key\": \"{}\\n{json_body}\\n{}\\n\"",
        header("PRIVATE KEY"),
        footer("PRIVATE KEY")
    );
    assert_eq!(
        masked(&json),
        format!(
            "\"private_key\": \"{}\\n{}\\n{}\\n\"",
            header("PRIVATE KEY"),
            stars(json_body.len()),
            footer("PRIVATE KEY")
        )
    );

    let concatenated = format!(
        "\"{}\\n\" +\n    \"cGVubnk=\\n\" +\n    \"{}\"",
        header("EC PRIVATE KEY"),
        footer("EC PRIVATE KEY")
    );
    assert_eq!(
        masked(&concatenated),
        format!(
            "\"{}\\n\" +\n    \"********\\n\" +\n    \"{}\"",
            header("EC PRIVATE KEY"),
            footer("EC PRIVATE KEY")
        )
    );

    let pgp = "PGP PRIVATE KEY BLOCK";
    assert_eq!(
        masked(&format!("{}\nAAAA\n{}", header(pgp), footer(pgp))),
        format!("{}\n****\n{}", header(pgp), footer(pgp))
    );

    let encrypted = format!(
        "{}\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,ABCD\n\nAAAA\n{}",
        header(rsa),
        footer(rsa)
    );
    assert_eq!(
        masked(&encrypted),
        format!(
            "{}\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,ABCD\n\n****\n{}",
            header(rsa),
            footer(rsa)
        )
    );
}

#[test]
fn private_key_headers_without_body_and_public_keys_stay() {
    for input in [
        format!("{}\nAAAA\n{}", header("PUBLIC KEY"), footer("PUBLIC KEY")),
        format!(
            "append(\"{}\\n\")\nencodeBase64Lines(key)\nappend(\"{}\\n\")",
            header("PRIVATE KEY"),
            footer("PRIVATE KEY")
        ),
        format!(
            "Use a `{}` header.\n\nIf you have one, configure it.",
            header("PRIVATE KEY")
        ),
    ] {
        assert_eq!(masked(&input), input);
    }
}

#[test]
fn detections_record_ranges_lines_hints_and_keyed_fingerprints() {
    let token = github();
    let text = format!("x\ny\nTOKEN={token}\nagain={token}\n");
    let (unmasked, found) = scan(&text, false);
    assert_eq!(unmasked, text, "without masking the bytes stay");
    assert_eq!(found.len(), 2);
    let first = &found[0];
    assert_eq!(first.rule, "github-pat");
    assert_eq!(first.line, 3);
    assert_eq!(
        &text[first.start as usize..first.end as usize],
        &token[4..],
        "the range covers the variable part"
    );
    assert_eq!(first.hint, format!("ghp_…{}", &token[token.len() - 4..]));
    assert_eq!(found[1].line, 4);
    assert_eq!(first.fingerprint, found[1].fingerprint);
    assert_eq!(first.fingerprint.len(), 64);

    let mut bytes = text.as_bytes().to_vec();
    let mut other = Vec::new();
    Credentials::get().scan(&mut bytes, false, &FingerprintKey::new([8; 32]), &mut other);
    assert_ne!(
        other[0].fingerprint, first.fingerprint,
        "fingerprints are keyed"
    );

    let rsa = "RSA PRIVATE KEY";
    let lines = body(2, 30);
    let (_, keys) = scan(
        &format!("{}\n{}\n{}", header(rsa), lines.join("\n"), footer(rsa)),
        true,
    );
    assert_eq!(keys[0].rule, "private-key");
    assert_eq!(keys[0].line, 2);
    assert_eq!(
        keys[0].hint,
        format!("RSA PRIVATE KEY …{}", &lines[1][60..])
    );
}

#[test]
fn payload_records_within_its_budget_and_counts_the_rest() {
    let mut payload = CredentialsPayload::default();
    assert!(payload.is_empty());
    let detection = Detection {
        rule: "github-pat".into(),
        start: 0,
        end: 1,
        line: 1,
        fingerprint: "0".repeat(64),
        hint: "ghp_…".into(),
    };
    let count = MAX_RECORDED_BYTES as usize / 3000 + 10;
    for i in 0..count {
        payload.push(&format!("{i:04000}"), vec![detection.clone()]);
    }
    assert!(payload.omitted > 0);
    assert_eq!(payload.files.len() as u64 + payload.omitted, count as u64);
}

#[test]
fn a_build_masks_indexed_content_and_records_detections() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let token = github();
    support::write(
        source.path(),
        "config/.env.production",
        &format!("A=1\nGITHUB_TOKEN={token}\n"),
    );
    support::write(source.path(), "src/lib.rs", "pub fn f() {}\n");
    let out = corfedo_indexer::build(
        source.path(),
        &support::options(output.path()),
        &Default::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        out.manifest.credentials(),
        corfedo_model::DatasetStatus::Complete
    );
    let payload = support::credentials(&out);
    assert_eq!(payload.omitted, 0);
    assert_eq!(payload.files.len(), 1);
    assert_eq!(payload.files[0].path, "config/.env.production");
    assert_eq!(payload.files[0].detections[0].line, 2);
    for (reference, path) in &out.artifacts {
        let bytes = std::fs::read(path).unwrap();
        assert!(
            !bytes.windows(token.len()).any(|w| w == token.as_bytes()),
            "{:?} holds the token",
            reference.kind()
        );
    }
    let shard = out
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == corfedo_model::ArtifactKind::Shard)
        .unwrap();
    let bytes = std::fs::read(&shard.1).unwrap();
    let hidden = format!("GITHUB_TOKEN=ghp_{}", stars(36));
    assert!(bytes.windows(hidden.len()).any(|w| w == hidden.as_bytes()));
}

#[test]
fn a_build_without_credentials_writes_an_empty_dataset() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    support::write(source.path(), "src/lib.rs", "pub fn f() {}\n");
    let out = corfedo_indexer::build(
        source.path(),
        &support::options(output.path()),
        &Default::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        out.manifest.credentials(),
        corfedo_model::DatasetStatus::Empty
    );
    assert!(support::credentials(&out).is_empty());
}

#[test]
fn unmasked_builds_keep_content_and_still_record_detections() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let token = github();
    support::write(
        source.path(),
        "src/config.rs",
        &format!("const T: &str = \"{token}\";\n"),
    );
    let mut options = support::options(output.path());
    options.credentials.mask = false;
    let out = corfedo_indexer::build(source.path(), &options, &Default::default(), |_| {}).unwrap();
    assert_eq!(support::credentials(&out).files.len(), 1);
    let shard = out
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == corfedo_model::ArtifactKind::Shard)
        .unwrap();
    let bytes = std::fs::read(&shard.1).unwrap();
    assert!(bytes.windows(token.len()).any(|w| w == token.as_bytes()));
}
