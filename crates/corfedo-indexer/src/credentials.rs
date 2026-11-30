//! Detection and masking of catalogued credentials in file bytes, before anything is extracted or indexed.
//!
//! The scan is linear: grouped vectorized searches for the three-byte prefixes of every anchor, then bounded
//! alphabet runs around each anchor. Masking overwrites secret bytes with `*` in place, so byte offsets and lines
//! stay those of the repository file, and a masked run cannot match again.
use aho_corasick::{AhoCorasick, Input, packed};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::ops::Range;
use std::sync::LazyLock;

/// The byte that replaces each secret byte.
pub const MASK: u8 = b'*';
/// Accounted bytes of the detections a build records (see `CredentialsPayload::push`); later detections are
/// masked and counted as omitted.
pub const MAX_RECORDED_BYTES: u64 = 8 * 1024 * 1024;

/// The workspace's HMAC-SHA256 key for fingerprints.
#[derive(Clone)]
pub struct FingerprintKey([u8; 32]);
impl FingerprintKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for FingerprintKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FingerprintKey([redacted])")
    }
}

/// How a build treats credentials: it always detects them and masks them when asked.
#[derive(Debug, Clone)]
pub struct CredentialPolicy {
    pub mask: bool,
    pub fingerprint_key: FingerprintKey,
}

/// One detected credential of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detection {
    pub rule: String,
    /// Half-open byte range of the secret bytes in the file.
    pub start: u64,
    pub end: u64,
    /// One-based line of `start`.
    pub line: u32,
    /// Lowercase hexadecimal HMAC-SHA256 of the normalized secret.
    pub fingerprint: String,
    /// The public prefix and at most four variable characters.
    pub hint: String,
}

/// A build's credentials dataset, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialFile {
    pub path: String,
    pub detections: Vec<Detection>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialsPayload {
    pub files: Vec<CredentialFile>,
    /// Detections past `MAX_RECORDED_BYTES`, masked but not recorded.
    pub omitted: u64,
    #[serde(skip)]
    accounted: u64,
}

impl CredentialsPayload {
    /// Records a file's detections while they fit the budget; the rest are counted as omitted.
    pub fn push(&mut self, path: &str, detections: Vec<Detection>) {
        let mut kept = Vec::new();
        for d in detections {
            let cost = (path.len() + d.rule.len() + d.fingerprint.len() + d.hint.len() + 96) as u64;
            if self.omitted == 0 && self.accounted + cost <= MAX_RECORDED_BYTES {
                self.accounted += cost;
                kept.push(d);
            } else {
                self.omitted += 1;
            }
        }
        if !kept.is_empty() {
            self.files.push(CredentialFile {
                path: path.into(),
                detections: kept,
            });
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.omitted == 0
    }
}

#[derive(Clone, Copy)]
struct Alphabet([bool; 256]);
impl Alphabet {
    const fn of(sets: &[&[u8]]) -> Self {
        let mut table = [false; 256];
        let mut s = 0;
        while s < sets.len() {
            let mut i = 0;
            while i < sets[s].len() {
                table[sets[s][i] as usize] = true;
                i += 1;
            }
            s += 1;
        }
        Self(table)
    }

    fn contains(&self, b: u8) -> bool {
        self.0[b as usize]
    }

    fn run(&self, bytes: &[u8]) -> usize {
        bytes
            .iter()
            .position(|b| !self.contains(*b))
            .unwrap_or(bytes.len())
    }
}

const LOWER: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
const UPPER: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const DIGITS: &[u8] = b"0123456789";
const HEX: &[u8] = b"0123456789abcdef";
const ALNUM: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS]);
const ALNUM_DASH: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"_-"]);
const ALNUM_UNDERSCORE: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"_"]);
const ALNUM_DOT: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"_.-"]);
const ALNUM_EQUALS: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"_=-"]);
const LOWER_HEX: Alphabet = Alphabet::of(&[HEX]);
const LOWER_HEX_DASH: Alphabet = Alphabet::of(&[HEX, b"-"]);
const MIXED_HEX: Alphabet = Alphabet::of(&[HEX, b"ABCDEF"]);
const UPPER_ALNUM: Alphabet = Alphabet::of(&[UPPER, DIGITS]);
const BASE64_URL: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"+/=_-"]);
const BASE64: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"+/="]);
const WORD: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"_"]);
const KEY_TYPE: Alphabet = Alphabet::of(&[UPPER, DIGITS, b" "]);
const SPACE: Alphabet = Alphabet::of(&[b" \t\r"]);
const QUOTE: Alphabet = Alphabet::of(&[b"\"'`"]);
/// Bytes around a quoted key body line: concatenation, separators and line continuations.
/// Indentation and quotes around an encrypted key's header fields.
const HEADER_TRIM: Alphabet = Alphabet::of(&[b" \t\r\"'`"]);
const CONCATENATION: Alphabet = Alphabet::of(&[b" \t\r+,;\\"]);
/// URL syntax (RFC 3986, with the non-ASCII bytes of IRIs, RFC 3987): a scheme, and the user, password and host
/// characters (unreserved, percent signs of `%HH` and sub-delimiters). User information leaves out `'`, which ends a
/// quoted string in code; a password may hold `@`, since clients take the last `@` of the authority as its end.
const SCHEME: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"+-."]);
const USER: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"-._~%!$&()*+,;=", NON_ASCII]);
const PASSWORD: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"-._~%!$&()*+,;=:@", NON_ASCII]);
const HOST: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"-._~%!$&'()*+,;=", NON_ASCII]);
const IP_LITERAL: Alphabet = Alphabet::of(&[LOWER, UPPER, DIGITS, b"-._~!$&'()*+,;=:"]);
/// The authority ends at the first byte outside these: `/`, `?`, `#`, whitespace, quotes and the like.
const AUTHORITY: Alphabet =
    Alphabet::of(&[LOWER, UPPER, DIGITS, b"-._~%!$&'()*+,;=:@[]", NON_ASCII]);
/// Bytes that start a template placeholder: `${HOST}`, `$HOST`, `{host}`, `%s`, `<host>`.
const PLACEHOLDER: Alphabet = Alphabet::of(&[b"${%<"]);
/// Bytes that start what is joined to a string literal ending at the `@`: a placeholder or the closing quote.
const SUBSTITUTED: Alphabet = Alphabet::of(&[b"${%<\"'`"]);
const NON_ASCII: &[u8] = &{
    let mut bytes = [0u8; 128];
    let mut i = 0;
    while i < 128 {
        bytes[i] = 128 + i as u8;
        i += 1;
    }
    bytes
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Token,
    PrivateKey,
    UrlPassword,
}

/// The bounded run left of an infix anchor.
#[derive(Clone, Copy)]
struct Before {
    alphabet: Alphabet,
    minimum: usize,
    maximum: usize,
    /// A longer run belongs to something else; otherwise it is clamped to the maximum.
    bounded: bool,
}

#[derive(Clone)]
struct Format {
    rule: &'static str,
    anchor: &'static [u8],
    kind: Kind,
    after: Alphabet,
    minimum_after: usize,
    /// A longer run is rejected; unbounded runs are masked whole.
    maximum_after: usize,
    before: Option<Before>,
}

fn prefixed(
    rule: &'static str,
    after: Alphabet,
    minimum_after: usize,
    anchors: &[&'static str],
) -> Vec<Format> {
    anchors
        .iter()
        .map(|a| Format {
            rule,
            anchor: a.as_bytes(),
            kind: Kind::Token,
            after,
            minimum_after,
            maximum_after: usize::MAX,
            before: None,
        })
        .collect()
}

fn infix(
    rule: &'static str,
    anchor: &'static str,
    before: Before,
    after: Alphabet,
    minimum_after: usize,
) -> Format {
    Format {
        rule,
        anchor: anchor.as_bytes(),
        kind: Kind::Token,
        after,
        minimum_after,
        maximum_after: usize::MAX,
        before: Some(before),
    }
}

fn special(rule: &'static str, anchor: &'static str, kind: Kind) -> Format {
    Format {
        rule,
        anchor: anchor.as_bytes(),
        kind,
        after: ALNUM,
        minimum_after: 0,
        maximum_after: usize::MAX,
        before: None,
    }
}

/// The catalogue: vendor token formats, private keys and URL passwords.
fn catalogue() -> Vec<Format> {
    let mut all = Vec::new();
    all.extend(prefixed(
        "anthropic-api-key",
        ALNUM_DASH,
        95,
        &["sk-ant-api03-"],
    ));
    all.extend(prefixed(
        "anthropic-admin-key",
        ALNUM_DASH,
        95,
        &["sk-ant-admin01-"],
    ));
    // The run left of T3BlbkFJ covers sk-, sk-proj-, sk-svcacct- and sk-admin-.
    all.push(infix(
        "openai-api-key",
        "T3BlbkFJ",
        Before {
            alphabet: ALNUM_DASH,
            minimum: 23,
            maximum: 256,
            bounded: false,
        },
        ALNUM_DASH,
        20,
    ));
    all.extend(prefixed(
        "openrouter-api-key",
        LOWER_HEX,
        64,
        &["sk-or-v1-"],
    ));
    all.extend(prefixed("google-api-key", ALNUM_DASH, 35, &["AIza"]));
    all.extend(prefixed("groq-api-key", ALNUM, 52, &["gsk_"]));
    all.extend(prefixed("xai-api-key", ALNUM, 80, &["xai-"]));
    all.extend(prefixed("perplexity-api-key", ALNUM, 48, &["pplx-"]));
    all.extend(prefixed("huggingface-token", ALNUM, 34, &["hf_"]));
    all.extend(prefixed("replicate-token", ALNUM, 37, &["r8_"]));
    all.extend(prefixed("github-pat", ALNUM, 36, &["ghp_"]));
    all.extend(prefixed(
        "github-fine-grained-pat",
        ALNUM_UNDERSCORE,
        82,
        &["github_pat_"],
    ));
    all.extend(prefixed(
        "github-app-token",
        ALNUM,
        36,
        &["gho_", "ghu_", "ghr_"],
    ));
    // Installation tokens are either 36 alphanumerics or the stateless `ghs_<app id>_<JWT>`.
    all.extend(prefixed("github-app-token", ALNUM_DOT, 36, &["ghs_"]));
    all.extend(prefixed("gitlab-pat", ALNUM_DOT, 20, &["glpat-"]));
    all.extend(prefixed(
        "gitlab-token",
        ALNUM_DOT,
        20,
        &[
            "gldt-", "glrt-", "glrtr-", "glptt-", "glsoat-", "glcbt-", "glft-", "glimt-", "gloas-",
            "glagent-", "glwt-", "glffct-",
        ],
    ));
    all.extend(prefixed(
        "atlassian-api-token",
        ALNUM_EQUALS,
        186,
        &["ATATT3"],
    ));
    all.extend(prefixed(
        "bitbucket-app-password",
        Alphabet::of(&[LOWER, UPPER, DIGITS, b"_=.-"]),
        32,
        &["ATBB"],
    ));
    all.extend(prefixed("npm-token", ALNUM, 36, &["npm_"]));
    all.extend(prefixed(
        "pypi-token",
        ALNUM_DASH,
        50,
        &["pypi-AgEIcHlwaS5vcmc"],
    ));
    all.extend(prefixed(
        "nuget-api-key",
        Alphabet::of(&[LOWER, DIGITS]),
        43,
        &["oy2"],
    ));
    all.extend(prefixed("docker-hub-pat", ALNUM_DASH, 27, &["dckr_pat_"]));
    all.extend(prefixed("docker-hub-oat", ALNUM_DASH, 27, &["dckr_oat_"]));
    all.extend(prefixed("postman-api-key", LOWER_HEX_DASH, 59, &["PMAK-"]));
    all.extend(prefixed("sentry-user-token", LOWER_HEX, 64, &["sntryu_"]));
    all.extend(prefixed(
        "sentry-org-token",
        BASE64_URL,
        60,
        &["sntrys_eyJ"],
    ));
    // Exactly 16: longer uppercase runs (DNA sequences start with ACCA) are not key IDs.
    for mut format in prefixed(
        "aws-access-key-id",
        UPPER_ALNUM,
        16,
        &["AKIA", "ASIA", "ABIA", "ACCA"],
    ) {
        format.maximum_after = 16;
        all.push(format);
    }
    all.extend(prefixed(
        "digitalocean-token",
        LOWER_HEX,
        64,
        &["dop_v1_", "doo_v1_", "dor_v1_"],
    ));
    all.extend(prefixed("digitalocean-token", LOWER_HEX, 32, &["dof_v1_"]));
    all.extend(prefixed(
        "vault-token",
        ALNUM_DASH,
        24,
        &["hvs.", "hvb.", "hvr."],
    ));
    all.push(infix(
        "terraform-cloud-token",
        ".atlasv1.",
        Before {
            alphabet: ALNUM,
            minimum: 14,
            maximum: 14,
            bounded: true,
        },
        ALNUM_EQUALS,
        60,
    ));
    all.extend(prefixed("pulumi-token", LOWER_HEX, 40, &["pul-"]));
    all.extend(prefixed(
        "doppler-token",
        ALNUM,
        40,
        &["dp.pt.", "dp.ct.", "dp.sa.", "dp.scim.", "dp.audit."],
    ));
    // Service tokens may carry a config segment: `dp.st.<config>.<token>`.
    all.extend(prefixed("doppler-token", ALNUM_DOT, 40, &["dp.st."]));
    all.extend(prefixed(
        "onepassword-service-account",
        BASE64,
        250,
        &["ops_eyJ"],
    ));
    all.extend(prefixed(
        "grafana-service-account",
        ALNUM_UNDERSCORE,
        41,
        &["glsa_"],
    ));
    all.extend(prefixed("newrelic-user-key", UPPER_ALNUM, 27, &["NRAK-"]));
    all.extend(prefixed("supabase-access-token", LOWER_HEX, 40, &["sbp_"]));
    all.extend(prefixed(
        "supabase-secret-key",
        ALNUM_DASH,
        31,
        &["sb_secret_"],
    ));
    let slack = Alphabet::of(&[LOWER, UPPER, DIGITS, b"-"]);
    all.extend(prefixed(
        "slack-token",
        slack,
        10,
        &[
            "xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-", "xoxe-", "xwfp-",
        ],
    ));
    all.extend(prefixed("slack-app-token", slack, 20, &["xapp-"]));
    all.extend(prefixed(
        "slack-webhook",
        Alphabet::of(&[LOWER, UPPER, DIGITS, b"/"]),
        30,
        &["https://hooks.slack.com/services/"],
    ));
    all.extend(prefixed(
        "discord-webhook",
        Alphabet::of(&[LOWER, UPPER, DIGITS, b"/_-"]),
        62,
        &[
            "https://discord.com/api/webhooks/",
            "https://discordapp.com/api/webhooks/",
            "https://ptb.discord.com/api/webhooks/",
            "https://canary.discord.com/api/webhooks/",
        ],
    ));
    all.push(infix(
        "telegram-bot-token",
        ":AA",
        Before {
            alphabet: Alphabet::of(&[DIGITS]),
            minimum: 8,
            maximum: 10,
            bounded: true,
        },
        ALNUM_DASH,
        33,
    ));
    all.extend(prefixed("sendgrid-api-key", ALNUM_DOT, 66, &["SG."]));
    all.extend(prefixed("linear-api-key", ALNUM, 40, &["lin_api_"]));
    all.extend(prefixed("notion-token", ALNUM, 46, &["ntn_"]));
    all.extend(prefixed("figma-token", ALNUM_DASH, 40, &["figd_"]));
    all.extend(prefixed(
        "stripe-live-key",
        ALNUM,
        24,
        &["sk_live_", "rk_live_"],
    ));
    all.extend(prefixed(
        "stripe-test-key",
        ALNUM,
        24,
        &["sk_test_", "rk_test_"],
    ));
    all.extend(prefixed("stripe-org-key", ALNUM, 24, &["sk_org_"]));
    all.extend(prefixed(
        "shopify-token",
        MIXED_HEX,
        32,
        &["shpat_", "shpca_", "shppa_", "shpss_"],
    ));
    all.extend(prefixed(
        "age-secret-key",
        Alphabet::of(&[b"QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7L"]),
        58,
        &["AGE-SECRET-KEY-1"],
    ));
    all.push(special("private-key", "-----BEGIN", Kind::PrivateKey));
    all.push(special("url-password", "://", Kind::UrlPassword));
    all
}

/// Prefixes per vectorized search; a single search over every prefix falls back to a slower automaton.
const GROUP_SIZE: usize = 16;

enum Finder {
    Packed(packed::Searcher),
    Automaton(AhoCorasick),
}

impl Finder {
    fn new(prefixes: &[&[u8]]) -> Self {
        let mut builder = packed::Config::new().builder();
        builder.extend(prefixes);
        match builder.build() {
            Some(searcher) => Self::Packed(searcher),
            None => Self::Automaton(
                AhoCorasick::new(prefixes).expect("anchor prefixes build an automaton"),
            ),
        }
    }

    fn find(&self, bytes: &[u8], from: usize) -> Option<usize> {
        match self {
            Self::Packed(s) => s.find_in(bytes, aho_corasick::Span::from(from..bytes.len())),
            Self::Automaton(a) => a.find(Input::new(bytes).range(from..)),
        }
        .map(|m| m.start())
    }
}

/// The compiled catalogue.
pub struct Credentials {
    formats: Vec<Format>,
    /// Formats by the anchor's first byte, longest anchor first.
    by_first: Vec<Vec<usize>>,
    finders: Vec<Finder>,
}
static CREDENTIALS: LazyLock<Credentials> = LazyLock::new(Credentials::compile);

/// A verified credential: the match, its secret parts and what a fingerprint covers.
struct Found {
    start: usize,
    end: usize,
    /// Byte ranges that are masked: the variable part of a token, a password, or each body line's base64.
    secret: Vec<Range<usize>>,
    /// The fingerprint covers the whole token, the password, or the concatenated key body.
    whole: bool,
    /// Text shown before `…` in the hint.
    label: Vec<u8>,
    /// Whether the hint ends with the last four secret characters; a password's does not.
    tail: bool,
}

impl Credentials {
    pub fn get() -> &'static Self {
        &CREDENTIALS
    }

    fn compile() -> Self {
        let formats = catalogue();
        let mut by_first = vec![Vec::new(); 256];
        for (i, f) in formats.iter().enumerate() {
            by_first[f.anchor[0] as usize].push(i);
        }
        for list in &mut by_first {
            list.sort_by_key(|i| std::cmp::Reverse(formats[*i].anchor.len()));
        }
        let mut prefixes: Vec<&[u8]> = formats.iter().map(|f| &f.anchor[..3]).collect();
        prefixes.sort_unstable();
        prefixes.dedup();
        let finders = prefixes.chunks(GROUP_SIZE).map(Finder::new).collect();
        Self {
            formats,
            by_first,
            finders,
        }
    }

    /// Detects catalogued credentials in `bytes`, appends them to `found` in file order and, with `mask`,
    /// overwrites their secret bytes with `*`. Evidently made-up token values are neither masked nor recorded.
    pub fn scan(
        &self,
        bytes: &mut [u8],
        mask: bool,
        key: &FingerprintKey,
        found: &mut Vec<Detection>,
    ) {
        let mut next: Vec<usize> = self
            .finders
            .iter()
            .map(|f| f.find(bytes, 0).unwrap_or(usize::MAX))
            .collect();
        let (mut position, mut floor) = (0, 0);
        let (mut line, mut line_from) = (1u32, 0usize);
        loop {
            let mut at = usize::MAX;
            for (g, finder) in self.finders.iter().enumerate() {
                if next[g] < position {
                    next[g] = finder.find(bytes, position).unwrap_or(usize::MAX);
                }
                at = at.min(next[g]);
            }
            if at == usize::MAX {
                break;
            }
            let hit = self.by_first[bytes[at] as usize]
                .iter()
                .map(|i| &self.formats[*i])
                .filter(|f| bytes[at..].starts_with(f.anchor))
                .find_map(|f| verify(bytes, at, floor, f).map(|v| (f, v)));
            let Some((format, hit)) = hit else {
                position = at + 1;
                continue;
            };
            position = hit.end;
            floor = hit.end;
            if hit.secret.is_empty() {
                continue;
            }
            let secret: Vec<u8> = if hit.whole {
                bytes[hit.start..hit.end].to_vec()
            } else {
                hit.secret
                    .iter()
                    .flat_map(|r| bytes[r.clone()].iter().copied())
                    .collect()
            };
            let variable: Vec<u8> = hit
                .secret
                .iter()
                .flat_map(|r| bytes[r.clone()].iter().copied())
                .collect();
            let start = hit.secret[0].start;
            let end = hit.secret[hit.secret.len() - 1].end;
            line += bytes[line_from..start]
                .iter()
                .filter(|b| **b == b'\n')
                .count() as u32;
            line_from = start;
            found.push(Detection {
                rule: format.rule.into(),
                start: start as u64,
                end: end as u64,
                line,
                fingerprint: fingerprint(key, &secret),
                hint: hint(&hit.label, hit.tail.then_some(&variable[..])),
            });
            if mask {
                for range in &hit.secret {
                    bytes[range.clone()].fill(MASK);
                }
            }
        }
    }
}

fn fingerprint(key: &FingerprintKey, secret: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(&key.0).expect("HMAC accepts any key length");
    mac.update(secret);
    let digest = mac.finalize().into_bytes();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The label, `…` and the last four secret characters, when shown.
fn hint(label: &[u8], variable: Option<&[u8]>) -> String {
    let tail = variable.map_or(&[][..], |v| &v[v.len().saturating_sub(4)..]);
    format!(
        "{}…{}",
        String::from_utf8_lossy(label),
        String::from_utf8_lossy(tail)
    )
}

fn verify(bytes: &[u8], at: usize, floor: usize, format: &Format) -> Option<Found> {
    match format.kind {
        Kind::PrivateKey => private_key(bytes, at),
        Kind::UrlPassword => url_password(bytes, at),
        Kind::Token => token(bytes, at, floor, format),
    }
}

fn token(bytes: &[u8], at: usize, floor: usize, format: &Format) -> Option<Found> {
    let anchor_end = at + format.anchor.len();
    let after = format.after.run(&bytes[anchor_end..]);
    if after < format.minimum_after || after > format.maximum_after {
        return None;
    }
    let end = anchor_end + after;
    let (start, shown) = match format.before {
        Some(before) => {
            let left = &bytes[floor.max(at.saturating_sub(before.maximum + 1))..at];
            let mut run = left
                .iter()
                .rev()
                .take_while(|b| before.alphabet.contains(**b))
                .count();
            if run > before.maximum && before.bounded {
                return None;
            }
            run = run.min(before.maximum);
            if run < before.minimum {
                return None;
            }
            (at - run, at - run)
        }
        None => {
            // Leading boundary: an anchor that starts a word does not continue one.
            if at > 0 && WORD.contains(bytes[at]) && WORD.contains(bytes[at - 1]) {
                return None;
            }
            (at, anchor_end)
        }
    };
    let secret = if made_up(&bytes[shown..end]) {
        vec![]
    } else {
        std::iter::once(shown..end).collect()
    };
    Some(Found {
        start,
        end,
        secret,
        whole: true,
        label: bytes[start..shown].to_vec(),
        tail: true,
    })
}

/// Documentation words of six or more letters: a five-letter word appears in about one random 36-character token
/// of a million.
const MADE_UP_WORDS: [&[u8]; 5] = [
    b"example",
    b"sample",
    b"placeholder",
    b"redacted",
    b"changeme",
];

/// A value whose variable part is evidently made up: a documentation word, a run of eight equal or consecutive
/// characters (case-folded; ten when hexadecimal), or at most four distinct characters.
pub fn made_up(value: &[u8]) -> bool {
    if value.is_empty() {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    if MADE_UP_WORDS
        .iter()
        .any(|w| lower.windows(w.len()).any(|x| x == *w))
    {
        return true;
    }
    let hex = lower.iter().all(|b| b.is_ascii_hexdigit());
    let run = if hex { 10 } else { 8 };
    let (mut same, mut ascending) = (1, 1);
    for pair in lower.windows(2) {
        same = if pair[1] == pair[0] { same + 1 } else { 1 };
        ascending = if pair[1] == pair[0].wrapping_add(1) {
            ascending + 1
        } else {
            1
        };
        if same >= run || ascending >= run {
            return true;
        }
    }
    let mut seen = [false; 256];
    lower
        .iter()
        .filter(|b| !std::mem::replace(&mut seen[**b as usize], true))
        .count()
        <= 4
}

/// `scheme://user:password@host`. The authority (at most 512 bytes) runs to the first `/`, `?`, `#` or byte outside URL
/// syntax, and its
/// user information to the last `@` (`\@`, as escaped in Perl and shell strings, counts as one). Scheme, user,
/// password and host must follow the URL grammar, so other text with `://`, `:` and `@` is not taken for a password.
/// A template placeholder may stand for the scheme or the host.
fn url_password(bytes: &[u8], at: usize) -> Option<Found> {
    if !url_scheme(&bytes[..at]) {
        return None;
    }
    let user = at + 3;
    let mut end = user;
    let mut last_at = None;
    while end < bytes.len() && end - user <= 512 {
        match bytes[end] {
            b'@' => last_at = Some((end, end + 1)),
            b'\\' if bytes.get(end + 1) == Some(&b'@') => {
                last_at = Some((end, end + 2));
                end += 1;
            }
            b if !AUTHORITY.contains(b) => break,
            _ => {}
        }
        end += 1;
    }
    if end - user > 512 {
        return None;
    }
    let (password_end, host) = last_at?;
    let colon = user + bytes[user..password_end].iter().position(|b| *b == b':')?;
    let password = colon + 1;
    if password == password_end
        || !url_part(&bytes[user..colon], USER)
        || !url_part(&bytes[password..password_end], PASSWORD)
        || !url_host(
            &bytes[host..end.max(host)],
            bytes.get(end.max(host)).copied(),
        )
    {
        return None;
    }
    // An environment variable names where the password comes from: $PASS, ${PASS}.
    // A password of only `*` is already masked or redacted.
    if bytes[password] == b'$' || bytes[password..password_end].iter().all(|b| *b == MASK) {
        return None;
    }
    Some(Found {
        start: at,
        end: password_end,
        secret: std::iter::once(password..password_end).collect(),
        whole: false,
        label: vec![],
        tail: false,
    })
}

/// Whether the text before `://` ends with a scheme (a letter, then letters, digits, `+`, `-` or `.`) or with a
/// template placeholder's closing `}`.
fn url_scheme(before: &[u8]) -> bool {
    let start = before
        .iter()
        .rposition(|b| !SCHEME.contains(*b))
        .map_or(0, |i| i + 1);
    if start == before.len() {
        return before.last() == Some(&b'}');
    }
    before[start].is_ascii_alphabetic() && before.len() - start <= 32
}

/// Whether every byte is in `alphabet` and every `%` starts a `%HH` escape.
fn url_part(bytes: &[u8], alphabet: Alphabet) -> bool {
    bytes.iter().enumerate().all(|(i, b)| {
        alphabet.contains(*b)
            && (*b != b'%'
                || bytes
                    .get(i + 1..i + 3)
                    .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)))
    })
}

/// Whether `host` (the authority after the last `@`) is a registered name or a bracketed IP literal with an optional
/// port, or is substituted: a template placeholder, or the end of a string literal that
/// the host is joined to (`next` is the byte that ends the authority).
fn url_host(host: &[u8], next: Option<u8>) -> bool {
    if host.is_empty() {
        return next.is_some_and(|b| SUBSTITUTED.contains(b));
    }
    if PLACEHOLDER.contains(host[0]) {
        return true;
    }
    let name = if host[0] == b'[' {
        let inside = IP_LITERAL.run(&host[1..]);
        if inside == 0 || host.get(1 + inside) != Some(&b']') {
            return false;
        }
        inside + 2
    } else {
        let run = HOST.run(host);
        if run == 0 || !url_part(&host[..run], HOST) {
            return false;
        }
        run
    };
    // A port ends the host; the code around the URL may follow it, as in `'…@localhost:5432').path`.
    match &host[name..] {
        [] => true,
        [b':', port @ ..] => {
            let digits = port.iter().take_while(|b| b.is_ascii_digit()).count();
            !port
                .get(digits)
                .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'[' | b']'))
        }
        _ => false,
    }
}

const PRIVATE_KEY: &[u8] = b"PRIVATE KEY";
const PRIVATE_KEY_BLOCK: &[u8] = b"PRIVATE KEY BLOCK";
const DASHES: &[u8] = b"-----";
const END: &[u8] = b"-----END";

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn line_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(bytes.len(), |n| from + n)
}

/// A `-----BEGIN … PRIVATE KEY-----` header masks the base64 of the body lines that follow it, up to the footer or
/// the first line that is not key body; a header without body lines masks nothing.
fn private_key(bytes: &[u8], at: usize) -> Option<Found> {
    let type_start = at + b"-----BEGIN".len();
    let type_len = KEY_TYPE.run(&bytes[type_start..]);
    let key_type = &bytes[type_start..type_start + type_len];
    if !(key_type.ends_with(PRIVATE_KEY) || key_type.ends_with(PRIVATE_KEY_BLOCK))
        || !bytes[type_start + type_len..].starts_with(DASHES)
    {
        return None;
    }
    let header_end = type_start + type_len + DASHES.len();
    let label = [key_type.trim_ascii(), b" "].concat();
    let first_end = line_end(bytes, header_end);
    let mut secret = Vec::new();
    // A key on one line (JSON, escaped newlines): the body up to the footer on the same line.
    if let Some(n) = find(&bytes[header_end..first_end], END) {
        if !body_line(bytes, header_end..header_end + n, &mut secret) {
            return None;
        }
        return Some(Found {
            start: at,
            end: header_end + n,
            secret,
            whole: false,
            label,
            tail: true,
        });
    }
    let mut cursor = first_end;
    let mut after_field = false;
    while cursor < bytes.len() {
        let start = cursor + 1;
        let end = line_end(bytes, start);
        let line = &bytes[start..end];
        if find(line, END).is_some() {
            break;
        }
        let content = trim(line, HEADER_TRIM);
        if content.starts_with(b"Proc-Type:") || content.starts_with(b"DEK-Info:") {
            after_field = true;
        } else if content.is_empty() && after_field {
            // The blank line after an encrypted key's header fields.
            after_field = false;
        } else if !body_line(bytes, start..end, &mut secret) {
            break;
        } else {
            after_field = false;
        }
        cursor = end;
    }
    if secret.is_empty() {
        return None;
    }
    let end = secret[secret.len() - 1].end;
    Some(Found {
        start: at,
        end,
        secret,
        whole: false,
        label,
        tail: true,
    })
}

fn trim(mut bytes: &[u8], set: Alphabet) -> &[u8] {
    while let [first, rest @ ..] = bytes
        && set.contains(*first)
    {
        bytes = rest;
    }
    while let [rest @ .., last] = bytes
        && set.contains(*last)
    {
        bytes = rest;
    }
    bytes
}

/// A line of key body: base64, possibly inside one string literal with concatenation around it (`"…\n" +`) and
/// split by escaped line breaks (`\n`, `\r`). Appends the base64 ranges and returns whether the line is body.
fn body_line(bytes: &[u8], line: Range<usize>, secret: &mut Vec<Range<usize>>) -> bool {
    let text = &bytes[line.clone()];
    let lead = text.iter().take_while(|b| SPACE.contains(**b)).count();
    let trimmed = trim(text, SPACE);
    let (from, content) = match trimmed.iter().position(|b| QUOTE.contains(*b)) {
        Some(open) => {
            let quote = trimmed[open];
            let Some(close) = trimmed
                .iter()
                .rposition(|b| *b == quote)
                .filter(|c| *c > open)
            else {
                return false;
            };
            if !trimmed[..open].iter().all(|b| CONCATENATION.contains(*b))
                || !trimmed[close + 1..]
                    .iter()
                    .all(|b| CONCATENATION.contains(*b))
            {
                return false;
            }
            (open + 1, &trimmed[open + 1..close])
        }
        None => (0, trimmed),
    };
    let base = line.start + lead + from;
    let mut parts = Vec::new();
    let mut segment = 0;
    let mut i = 0;
    while i <= content.len() {
        let escape =
            i + 1 < content.len() && content[i] == b'\\' && matches!(content[i + 1], b'n' | b'r');
        if i == content.len() || escape {
            let part = &content[segment..i];
            if !part.iter().all(|b| BASE64.contains(*b)) {
                return false;
            }
            if !part.is_empty() {
                parts.push(base + segment..base + i);
            }
            i += if escape { 2 } else { 1 };
            segment = i;
        } else {
            i += 1;
        }
    }
    if parts.is_empty() {
        return false;
    }
    secret.extend(parts);
    true
}
