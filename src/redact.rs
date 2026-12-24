//! Secrets are removed before anything reaches disk. The database takes text
//! only as [`Redacted`] and ids only as [`SafeId`], and only this module makes
//! either, so an unredacted write doesn't compile.
//!
//! Patterns miss things. `memoryd forget` is the backstop.

use std::borrow::Cow;
use std::cell::Cell;

use anyhow::{Context, Result, ensure};
use regex::{Captures, Regex};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Bump when the rules change: stored text is then redacted again.
pub const VERSION: u32 = 1;

const MARK: &str = "[redacted]";
const DATA_MARK: &str = "[data removed]";

/// Bounds on user-supplied patterns (C14).
const MAX_CUSTOM_PATTERNS: usize = 64;
const MAX_PATTERN_CHARS: usize = 4096;
/// Unbroken base64 this long is a file or an image, not text.
const DATA_RUN: usize = 1000;
const DATA_URL: &str =
    r"data:[A-Za-z0-9.+-]+/[A-Za-z0-9.+-]+(?:;[A-Za-z0-9.=+-]+)*;base64,[A-Za-z0-9+/]+={0,2}";
/// Field names whose values are secrets.
const SECRET_FIELD: &str = r"(?i)passw|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential|cookie|authorization";

struct Rule {
    pattern: &'static str,
    /// What counts are reported under.
    category: &'static str,
    /// A cheap test that must pass before the rule runs at all.
    gate: Option<&'static str>,
    /// The capture group holding the secret; 0 is the whole match.
    group: usize,
    /// Tells a secret from code that only looks like one.
    check: fn(&Captures) -> bool,
}

/// A rule whose whole match is always a secret.
const fn rule(pattern: &'static str) -> Rule {
    Rule {
        pattern,
        category: "token",
        gate: None,
        group: 0,
        check: always,
    }
}

const RULES: &[Rule] = &[
    // PEM and PGP private keys, up to the end marker or the end of the text.
    Rule {
        category: "private-key",
        ..rule(
            r"-----BEGIN[A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?:\\[rn]|\s)*(?:[A-Za-z-]+: [^\\\r\n]*(?:\\[rn]|\s)+)*[A-Za-z0-9+/=]{16}[\s\S]*?(?:-----END[A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
        )
    },
    // Token formats of common providers.
    rule(r"(?-u:\b)sk-ant-[A-Za-z0-9_-]{20,}"),
    Rule {
        check: match_has_digit,
        ..rule(r"(?-u:\b)sk-[A-Za-z0-9_-]{20,}")
    },
    rule(r"(?-u:\b)gh[pousr]_[A-Za-z0-9]{30,}"),
    rule(r"(?-u:\b)github_pat_[A-Za-z0-9_]{22,}"),
    rule(r"(?-u:\b)glpat-[A-Za-z0-9_-]{20,}"),
    rule(r"(?-u:\b)xox[abeoprs]-[A-Za-z0-9-]{10,}"),
    rule(r"(?-u:\b)xapp-[0-9]-[A-Za-z0-9-]{10,}"),
    rule(r"https://hooks\.slack\.com/(?:services|triggers)/[A-Za-z0-9/_-]{16,}"),
    rule(r"https://(?:ptb\.|canary\.)?discord(?:app)?\.com/api/webhooks/[0-9]+/[A-Za-z0-9_-]+"),
    rule(r"(?-u:\b)(?:AKIA|ASIA)[A-Z0-9]{16}(?-u:\b)"),
    rule(r"(?-u:\b)AIza[A-Za-z0-9_-]{35}"),
    rule(r"(?-u:\b)ya29\.[A-Za-z0-9_-]{20,}"),
    rule(r"(?-u:\b)[rs]k_(?:live|test)_[A-Za-z0-9]{16,}"),
    rule(r"(?-u:\b)whsec_[A-Za-z0-9]{24,}"),
    rule(r"(?-u:\b)npm_[A-Za-z0-9]{36}"),
    rule(r"(?-u:\b)pypi-AgE[A-Za-z0-9_-]{50,}"),
    rule(r"(?-u:\b)hf_[A-Za-z0-9]{30,}"),
    rule(r"(?-u:\b)gsk_[A-Za-z0-9]{40,}"),
    rule(r"(?-u:\b)xai-[A-Za-z0-9]{40,}"),
    rule(r"(?-u:\b)SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}"),
    rule(r"(?-u:\b)SK[0-9a-f]{32}(?-u:\b)"),
    rule(r"(?-u:\b)dop_v1_[a-f0-9]{64}"),
    rule(r"(?-u:\b)[0-9]{8,10}:[A-Za-z0-9_-]{35}"),
    // JSON Web Tokens.
    rule(r"(?-u:\b)eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}"),
    // Authorization and cookie headers.
    Rule {
        category: "header",
        group: 1,
        check: header_value,
        ..rule(
            r#"(?i)(?-u:\b)authorization\\?["']?\s*[:=]\s*\\?["']?(?:(?:bearer|basic|token|apikey)\s+)?([^\s"'\\,;`]{8,})"#,
        )
    },
    Rule {
        category: "header",
        group: 1,
        check: value_has_digit,
        ..rule(r"(?i)(?-u:\b)bearer\s+([A-Za-z0-9._~+/=-]{16,})")
    },
    Rule {
        category: "header",
        group: 1,
        ..rule(r#"(?i)(?-u:\b)(?:set-)?cookie:\s*([A-Za-z0-9_.-]+=[^\r\n"'\\]{4,})"#)
    },
    // Passwords in URLs.
    Rule {
        category: "url-password",
        gate: Some("://"),
        group: 1,
        check: literal_value,
        ..rule(r#"(?-u:\b)[A-Za-z][A-Za-z0-9+.-]*://[^\s:/@"'<>\\]*:([^\s/@"'<>\\]+)@"#)
    },
    // NAME=value, "name": "value" and name: value, where the name says secret.
    Rule {
        category: "assignment",
        gate: Some(r"(?i)passw|pwd|secret|token|key|credential"),
        group: 2,
        check: assigned_value,
        ..rule(
            r#"(?i)([A-Za-z0-9_.-]*(?:passw|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)[A-Za-z0-9_.-]*)\\?["']?\s*(?:=>|:=|=|:)\s*\\?["']?([^\s"'\\,;`]{4,})"#,
        )
    },
    // Command-line flags: --token abc, --password=abc.
    Rule {
        category: "flag",
        gate: Some(r"(?i)-(?:pass|pwd|token|api|secret|client)"),
        group: 1,
        check: flag_value,
        ..rule(
            r#"(?i)(?:^|\s)--?(?:password|passwd|pass|pwd|token|api-?key|secret|client-secret)(?:\s+|=)\\?["']?([^\s"'\\-][^\s"'\\]{3,})"#,
        )
    },
];

fn always(_: &Captures) -> bool {
    true
}

fn match_has_digit(found: &Captures) -> bool {
    found[0].bytes().any(|b| b.is_ascii_digit())
}

fn value_has_digit(found: &Captures) -> bool {
    found[1].bytes().any(|b| b.is_ascii_digit())
}

/// A header value that is a token rather than code.
fn header_value(found: &Captures) -> bool {
    let value = &found[1];
    looks_secret(value) && (value.len() >= 20 || value.bytes().any(|b| b.is_ascii_digit()))
}

fn literal_value(found: &Captures) -> bool {
    is_literal(&found[1])
}

fn flag_value(found: &Captures) -> bool {
    looks_secret(&found[1])
}

fn assigned_value(found: &Captures) -> bool {
    let name = found[1].to_ascii_lowercase();
    let value = &found[2];
    let number = value
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'.' || b == b'_');
    looks_secret(value)
        && !describes_a_secret(&name)
        // `PWD=/home/me` is the shell's working directory.
        && name != "pwd"
        && name != "oldpwd"
        // `self.token = token` passes a variable on.
        && !name.ends_with(&value.to_ascii_lowercase())
        // `max_tokens: 4096` is a count.
        && !(number && name.contains("token"))
}

/// Not a variable, a template, a reference or an earlier mark.
fn is_literal(value: &str) -> bool {
    !value.starts_with(['$', '%', '{', '<', '[', ':', '=', '&'])
}

fn looks_secret(value: &str) -> bool {
    const CODE: &[&str] = &[
        "true",
        "false",
        "null",
        "none",
        "nil",
        "undefined",
        "string",
        "str",
        "bool",
        "boolean",
        "number",
        "integer",
        "object",
        "bytes",
        "optional",
        "required",
        "await",
        "new",
        "match",
        "self",
        "this",
        "function",
        "async",
        "return",
    ];
    // `password: str)` ends where the code around it does.
    let word = value.trim_end_matches([')', ']', '}', '>', '.']);
    let first = value.chars().next();
    is_literal(value)
        && !value.contains(['(', '['])
        && !(value.contains('<') && value.contains('>'))
        && !CODE.iter().any(|code| word.eq_ignore_ascii_case(code))
        // "****" and "xxxx" are masks.
        && value.chars().any(|c| Some(c) != first)
        && !is_dotted_name(word)
}

/// `process.env.TOKEN` is a reference, not a secret.
fn is_dotted_name(value: &str) -> bool {
    value.contains('.')
        && value.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// `token_type` or `password_file` say something about a secret.
fn describes_a_secret(name: &str) -> bool {
    const ENDINGS: &[&str] = &[
        "type", "url", "uri", "endpoint", "file", "path", "name", "field", "env", "var", "count",
        "limit", "length", "len", "expiry", "ttl", "hint", "label", "kind",
    ];
    name.contains("tokeniz") || ENDINGS.iter().any(|ending| name.ends_with(ending))
}

/// Text that has been through the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted(String);

impl Redacted {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_blank(&self) -> bool {
        self.0.trim().is_empty()
    }

    /// Only the first and last `keep` bytes, for long tool output. Redaction
    /// has already seen the whole text, so the cut can't split a secret and
    /// hide it from a rule.
    pub fn cut_middle(self, keep: usize) -> Redacted {
        let text = self.0;
        if text.len() <= keep.saturating_mul(2) {
            return Redacted(text);
        }
        let mut head = keep;
        while !text.is_char_boundary(head) {
            head -= 1;
        }
        let mut tail = text.len() - keep;
        while !text.is_char_boundary(tail) {
            tail += 1;
        }
        Redacted(format!(
            "{}\n[... {} bytes cut ...]\n{}",
            &text[..head],
            tail - head,
            &text[tail..]
        ))
    }

    /// The first line with text, at most `max` characters: a title.
    pub fn headline(&self, max: usize) -> Redacted {
        let line = self
            .0
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        let mut out: String = line.chars().take(max).collect();
        if out.len() < line.len() {
            out.push('…');
        }
        Redacted(out)
    }
}

/// An id that is safe to store: the tool's own if it looks like an id, else a
/// hash of it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeId(String);

impl SafeId {
    /// For messages the tool gives no id: their place in the source. These
    /// start with `~`, and mean nothing outside their own session.
    pub fn local((file, line, block): (usize, u64, usize)) -> SafeId {
        SafeId(format!("~{file}:{line}:{block}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the same message carries this id in a copy of the session.
    pub fn is_global(&self) -> bool {
        !self.0.starts_with('~')
    }
}

pub struct Redactor {
    rules: Vec<(&'static Rule, Regex, Option<Regex>)>,
    custom: Vec<Regex>,
    data_url: Regex,
    secret_field: Regex,
    version: String,
    /// Matches hidden by each rule, aligned with `rules`.
    rule_hits: Vec<Cell<u64>>,
    /// Data URLs and base64 blobs stripped.
    data_hits: Cell<u64>,
    /// JSON fields hidden because their name says secret.
    field_hits: Cell<u64>,
    /// Matches hidden by the user's own patterns.
    custom_hits: Cell<u64>,
}

impl Redactor {
    /// The built-in rules plus `custom`, the user's `privacy.redact_patterns`.
    pub fn new(custom: &[String]) -> Result<Redactor> {
        let mut rules = Vec::with_capacity(RULES.len());
        for rule in RULES {
            let gate = rule.gate.map(Regex::new).transpose()?;
            rules.push((rule, Regex::new(rule.pattern)?, gate));
        }
        let version = if custom.is_empty() {
            VERSION.to_string()
        } else {
            let digest = format!("{:x}", Sha256::digest(custom.join("\n")));
            format!("{VERSION}+{}", &digest[..16])
        };
        ensure!(
            custom.len() <= MAX_CUSTOM_PATTERNS,
            "privacy.redact_patterns has {} entries; at most {MAX_CUSTOM_PATTERNS} are allowed",
            custom.len()
        );
        let custom = custom
            .iter()
            .map(|pattern| {
                ensure!(
                    pattern.chars().count() <= MAX_PATTERN_CHARS,
                    "privacy.redact_patterns entry is too long; at most {MAX_PATTERN_CHARS} characters are allowed"
                );
                let regex = Regex::new(pattern)
                    .with_context(|| format!("bad privacy.redact_patterns entry {pattern:?}"))?;
                ensure!(
                    !regex.is_match(""),
                    "privacy.redact_patterns entry {pattern:?} matches empty text"
                );
                Ok(regex)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Redactor {
            rule_hits: vec![Cell::new(0); RULES.len()],
            data_hits: Cell::new(0),
            field_hits: Cell::new(0),
            custom_hits: Cell::new(0),
            rules,
            custom,
            data_url: Regex::new(DATA_URL)?,
            secret_field: Regex::new(SECRET_FIELD)?,
            version,
        })
    }

    /// Identifies these rules; rows stored under other rules are redone.
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn text(&self, input: &str) -> Redacted {
        // Iterative matching: a replacement can join prefix and suffix into
        // something a later rule must see, so run passes until the text
        // stops changing (bounded; replacements only ever insert the mark).
        let mut text = input.to_string();
        for _ in 0..4 {
            let once = self.once(&text);
            if once == text {
                break;
            }
            text = once;
        }
        Redacted(text)
    }

    /// The final scan of an assembled string, at an output boundary.
    ///
    /// Ingest redacts each piece it stores; strings built afterwards — a
    /// search excerpt, an MCP payload, a formatted error — get this last
    /// pass over the whole assembled text, so a secret split across pieces
    /// at ingest, or left by older rules in a stored row, still goes.
    pub fn final_scan(&self, input: &str) -> Redacted {
        self.text(input)
    }

    /// [`Self::final_scan`] for every string in a JSON value, keys included.
    pub fn scan_json(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.final_scan(text).0),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.scan_json(v)).collect()),
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(name, v)| (self.final_scan(name).0, self.scan_json(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn once(&self, input: &str) -> String {
        let mut text = self.builtin(input);
        for regex in &self.custom {
            let hits = Cell::new(0u64);
            let replaced = match regex.replace_all(&text, |_: &Captures| {
                hits.set(hits.get() + 1);
                MARK
            }) {
                Cow::Owned(new) => Some(new),
                Cow::Borrowed(_) => None,
            };
            if let Some(new) = replaced {
                text = new;
                self.custom_hits.set(self.custom_hits.get() + hits.get());
            }
        }
        text
    }

    /// How much each kind of rule has hidden in this process, by category.
    /// Empty categories are left out; the busiest comes first.
    pub fn counts(&self) -> Vec<(&'static str, u64)> {
        let mut totals: Vec<(&'static str, u64)> = Vec::new();
        let mut add = |category: &'static str, hits: u64| {
            if hits == 0 {
                return;
            }
            match totals.iter_mut().find(|(name, _)| *name == category) {
                Some((_, total)) => *total += hits,
                None => totals.push((category, hits)),
            }
        };
        for (index, (rule, _, _)) in self.rules.iter().enumerate() {
            add(rule.category, self.rule_hits[index].get());
        }
        add("data", self.data_hits.get());
        add("field", self.field_hits.get());
        add("custom", self.custom_hits.get());
        totals.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        totals
    }

    /// The built-in rules alone.
    fn builtin(&self, input: &str) -> String {
        let mut text = self.strip_data(input);
        for (index, (rule, regex, gate)) in self.rules.iter().enumerate() {
            if gate.as_ref().is_some_and(|gate| !gate.is_match(&text)) {
                continue;
            }
            let hits = Cell::new(0u64);
            let replaced = match regex.replace_all(&text, |found: &Captures| {
                let made = replacement(rule, &text, found);
                if made.as_str() != &found[0] {
                    hits.set(hits.get() + 1);
                }
                made
            }) {
                Cow::Owned(new) => Some(new),
                Cow::Borrowed(_) => None,
            };
            if let Some(new) = replaced {
                text = new;
                let cell = &self.rule_hits[index];
                cell.set(cell.get() + hits.get());
            }
        }
        text
    }

    /// Redacts every string in `value`, and whatever sits under a field named
    /// like a secret, then writes it back out as JSON.
    pub fn json(&self, value: &Value) -> Redacted {
        Redacted(self.scrub(value).to_string())
    }

    fn scrub(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text).0),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.scrub(v)).collect()),
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(name, v)| {
                        let v = if self.is_secret_field(name, v) {
                            self.field_hits.set(self.field_hits.get() + 1);
                            Value::String(MARK.to_string())
                        } else {
                            self.scrub(v)
                        };
                        (self.text(name).0, v)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn is_secret_field(&self, name: &str, value: &Value) -> bool {
        let lower = name.to_ascii_lowercase();
        if !self.secret_field.is_match(name) || describes_a_secret(&lower) {
            return false;
        }
        match value {
            Value::String(text) => !text.is_empty() && is_literal(text),
            // `max_tokens` is a count; a numeric password is not.
            Value::Number(_) => !lower.contains("token"),
            _ => false,
        }
    }

    /// Only the built-in rules apply to ids: a user's new pattern must not
    /// rename sessions, or what `forget` removed would look new again.
    pub fn id(&self, raw: &str) -> SafeId {
        let clean = !raw.is_empty()
            && raw.len() <= 200
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-#/:".contains(&b))
            && self.builtin(raw) == raw;
        if clean {
            SafeId(raw.to_string())
        } else {
            SafeId(format!("h-{}", &format!("{:x}", Sha256::digest(raw))[..32]))
        }
    }

    /// Drops embedded files and images: data URLs and long base64 runs.
    fn strip_data(&self, input: &str) -> String {
        let url_hits = Cell::new(0u64);
        let text = self.data_url.replace_all(input, |_: &Captures| {
            url_hits.set(url_hits.get() + 1);
            DATA_MARK
        });
        let bytes = text.as_bytes();
        let is_base64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
        let mut out = String::with_capacity(text.len());
        let (mut kept, mut at) = (0, 0);
        while at < bytes.len() {
            if !is_base64(bytes[at]) {
                at += 1;
                continue;
            }
            let start = at;
            while at < bytes.len() && is_base64(bytes[at]) {
                at += 1;
            }
            if at - start >= DATA_RUN {
                while bytes.get(at) == Some(&b'=') {
                    at += 1;
                }
                self.data_hits.set(self.data_hits.get() + 1);
                out.push_str(&text[kept..start]);
                out.push_str(DATA_MARK);
                kept = at;
            }
        }
        self.data_hits.set(self.data_hits.get() + url_hits.get());
        out.push_str(&text[kept..]);
        out
    }
}

fn replacement(rule: &Rule, text: &str, found: &Captures) -> String {
    let all = found.get(0).expect("group 0 always matches");
    let secret = found.get(rule.group).unwrap_or(all);
    if !(rule.check)(found) {
        return all.as_str().to_string();
    }
    format!(
        "{}{MARK}{}",
        &text[all.start()..secret.start()],
        &text[secret.end()..all.end()]
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn redactor() -> Redactor {
        Redactor::new(&[]).unwrap()
    }

    fn run(text: &str) -> String {
        redactor().text(text).0
    }

    /// (text, the part that must go). Assembled here so that no token-shaped
    /// string is committed.
    fn fakes() -> Vec<(String, String)> {
        let repeat = |unit: &str, len: usize| unit.chars().cycle().take(len).collect::<String>();
        let tokens = [
            format!("sk-ant-api03-{}", repeat("Ab1Cd2Ef3G", 40)),
            format!("sk-proj-{}", repeat("x9Y8z7W6v5", 40)),
            format!("ghp_{}", repeat("a1B2c3D4e5", 36)),
            format!("github_pat_{}", repeat("11ABCDEFG0", 40)),
            format!("glpat-{}", repeat("q1w2e3r4t5", 20)),
            format!("xoxb-{}", repeat("1234567890-ab", 30)),
            format!("AKIA{}", repeat("Q7W3E9R1", 16)),
            format!("AIza{}", repeat("Sy1_-abcde", 35)),
            format!("sk_live_{}", repeat("4eC39HqLyj", 24)),
            format!("npm_{}", repeat("npm1Token2", 36)),
            format!("pypi-AgE{}", repeat("IcHlwaS5vcmc", 60)),
            format!("hf_{}", repeat("AbCdEfGhIj", 34)),
            format!(
                "SG.{}.{}",
                repeat("ngeVfQFYQl", 22),
                repeat("U0hT9QyNbR", 43)
            ),
            format!("123456789:{}", repeat("AAHdqTcvCH1vGWJxfSe", 35)),
            format!(
                "eyJ{}.eyJ{}.{}",
                repeat("hbGciOiJIUzI1NiJ9", 17),
                repeat("zdWIiOiIxMjM0In0", 16),
                repeat("SflKxwRJSMeKKF2QT4", 30)
            ),
        ];
        let mut fakes: Vec<(String, String)> = tokens
            .into_iter()
            .map(|t| (format!("run it with {t} please"), t))
            .collect();

        let body = repeat("MIIEowIBAAKCAQEA0Z3VS5JJ", 48);
        let begin = format!("-----BEGIN {}-----", "RSA PRIVATE KEY");
        let end = format!("-----END {}-----", "RSA PRIVATE KEY");
        let value = repeat("Tr0ub4dor&3x", 12);
        for text in [
            format!("{begin}\n{body}\n{end}\n"),
            format!("\"key\": \"{begin}\\n{body}\\n{end}\\n\""),
            format!("{begin}\nProc-Type: 4,ENCRYPTED\n\n{body}"),
        ] {
            fakes.push((text, body.clone()));
        }
        for text in [
            format!("Authorization: Bearer {value}x"),
            format!("\"Authorization\": \"Basic {value}\""),
            format!("-H 'authorization: token {value}'"),
            format!("postgres://app:{value}@db.internal:5432/main"),
            format!("API_KEY={value}"),
            format!("export DB_PASSWORD='{value}'"),
            format!("{{\"password\": \"{value}\"}}"),
            format!("{{\\\"client_secret\\\": \\\"{value}\\\"}}"),
            format!("aws_secret_access_key: {value}"),
            format!("mytool --token {value} --verbose"),
            format!("login --password={value}"),
            format!("Cookie: session={value}; theme=dark"),
        ] {
            fakes.push((text, value.clone()));
        }
        fakes
    }

    #[test]
    fn removes_fake_secrets() {
        for (text, secret) in fakes() {
            let out = run(&text);
            assert!(!out.contains(&secret), "{text:?} -> {out:?}");
            assert!(out.contains(MARK), "{out:?}");
        }
    }

    #[test]
    fn redacting_twice_changes_nothing() {
        let all: Vec<String> = fakes().into_iter().map(|(text, _)| text).collect();
        for text in all.iter().chain([&all.join("\n")]) {
            let once = run(text);
            assert_eq!(run(&once), once, "{text:?}");
        }
    }

    #[test]
    fn leaves_ordinary_code_alone() {
        for text in [
            "let token = tokenizer.next_token();",
            "api_key = os.environ[\"API_KEY\"]",
            "const apiKey = process.env.API_KEY;",
            "def login(user: str, password: str) -> None:",
            "fn check(token: &str, secret: Vec<u8>) -> bool",
            "password: Option<String>,",
            "max_tokens: 4096",
            "token_type: Bearer",
            "PWD=/home/me/code/app",
            "self.token = token",
            "const token = await getToken();",
            "mytool --token-file /etc/token",
            "authorization = request.headers.get(name)",
            "Authorization: ${API_TOKEN}",
            "git checkout task-1234-add-the-feature-flags-now",
            "sk-estimator-based-pipeline-configuration",
            "curl http://localhost:3000/@vite/client",
            "git@github.com:org/repo.git",
            "postgres://app:${DB_PASSWORD}@db/main",
            "Bearer authentication-is-required",
            "enum Token { Word, Comma }",
            "use crate::token::Kind;",
        ] {
            assert_eq!(run(text), text);
        }
    }

    #[test]
    fn redacts_json_by_field_name_and_content() {
        let jwt = format!("eyJ{0}.eyJ{0}.{0}", "abcdefgh12");
        let input = json!({
            "command": format!("curl -H 'X-Auth: {jwt}'"),
            "api_key": "several plain words",
            "max_tokens": 10,
            "nested": [{"DB_PASSWORD": "pw pw pw"}, {"password": 918273}],
            "token_file": "/etc/token",
        });
        let out: Value = serde_json::from_str(redactor().json(&input).as_str()).unwrap();
        assert_eq!(out["command"], "curl -H 'X-Auth: [redacted]'");
        assert_eq!(out["api_key"], MARK);
        assert_eq!(out["max_tokens"], 10);
        assert_eq!(out["nested"][0]["DB_PASSWORD"], MARK);
        assert_eq!(out["nested"][1]["password"], MARK);
        assert_eq!(out["token_file"], "/etc/token");
    }

    #[test]
    fn custom_patterns_apply_and_change_the_version() {
        let custom = Redactor::new(&[r"ACME-\d{6}".to_string()]).unwrap();
        assert_eq!(custom.text("id ACME-123456.").as_str(), "id [redacted].");
        assert_ne!(custom.version(), redactor().version());
        // Ids keep their names whatever the user's patterns say.
        assert_eq!(custom.id("ACME-123456").as_str(), "ACME-123456");
        assert!(
            Redactor::new(&["x*".to_string()]).is_err(),
            "matches nothing"
        );
        assert!(Redactor::new(&["(".to_string()]).is_err());
    }

    #[test]
    fn drops_embedded_data() {
        let blob = "QUJD".repeat(400);
        assert_eq!(run(&format!("a {blob}== b")), "a [data removed] b");
        assert_eq!(
            run("<img src=\"data:image/png;base64,iVBORw0KGgo=\">"),
            "<img src=\"[data removed]\">"
        );
        let short = "QUJD".repeat(100);
        assert_eq!(run(&short), short);
    }

    #[test]
    fn cuts_the_middle_on_character_boundaries() {
        let text = format!("start{}end", "é".repeat(100));
        let cut = redactor().text(&text).cut_middle(10);
        assert!(cut.as_str().starts_with("startéé\n[... "), "{cut:?}");
        assert!(cut.as_str().ends_with(" bytes cut ...]\néééend"), "{cut:?}");
        let short = redactor().text("short").cut_middle(10);
        assert_eq!(short.as_str(), "short");
    }

    #[test]
    fn headline_is_the_first_line_with_text() {
        let title = redactor().text("\n\n  Fix the bug  \nmore").headline(7);
        assert_eq!(title.as_str(), "Fix the…");
    }

    #[test]
    fn keeps_real_ids_and_hashes_the_rest() {
        let r = redactor();
        for id in [
            "0b6c2d1e-7a4f-4c1b-9a52-1f0e2d3c4b5a",
            "0b6c2d1e-7a4f-4c1b-9a52-1f0e2d3c4b5a/a36efb2a1231c41e2",
            "0b6c2d1e-7a4f-4c1b-9a52-1f0e2d3c4b5a#3",
        ] {
            assert_eq!(r.id(id).as_str(), id);
            assert!(r.id(id).is_global());
        }
        let token = format!("ghp_{}", "a1B2".repeat(9));
        for odd in [token.as_str(), "has spaces", "~1:2:3", ""] {
            assert!(r.id(odd).as_str().starts_with("h-"), "{odd}");
        }
        assert!(!SafeId::local((0, 3, 1)).is_global());
    }

    #[test]
    fn final_scan_catches_secrets_assembled_from_pieces() {
        // Neither piece matches alone; the assembled string does.
        let secret = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        let (head, tail) = secret.split_at(secret.len() / 2);
        let r = redactor();
        assert_eq!(r.final_scan(head).as_str(), head);
        assert_eq!(r.final_scan(tail).as_str(), tail);
        let joined = r.final_scan(&format!("use {head}{tail} now"));
        assert!(!joined.as_str().contains(&secret), "{joined:?}");
        assert!(joined.as_str().contains(MARK), "{joined:?}");
    }

    #[test]
    fn scan_json_scrubs_values_and_keys() {
        let secret = format!("sk-ant-api03-{}", "Ab1Cd2Ef3G".repeat(4));
        let value = json!({ secret.clone(): ["plain", format!("x {secret} y")] });
        let out = redactor().scan_json(&value);
        let text = out.to_string();
        assert!(!text.contains(&secret), "{text}");
        assert!(text.contains("plain"));
    }

    #[test]
    fn counts_are_by_category() {
        let value = "Tr0ub4dor&3x".repeat(12);
        let r = Redactor::new(&["specialword[0-9]+".to_string()]).unwrap();
        let _ = r.text(&format!(
            "Authorization: Bearer {value}x specialword42 API_KEY={value}"
        ));
        let counts = r.counts();
        assert!(counts.contains(&("header", 1)), "{counts:?}");
        assert!(counts.contains(&("assignment", 1)), "{counts:?}");
        assert!(counts.contains(&("custom", 1)), "{counts:?}");
    }

    #[test]
    fn a_private_key_and_a_data_blob_count_under_their_categories() {
        let body = "MIIEowIBAAKCAQEA0Z3VS5JJ".repeat(20);
        let key =
            format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n");
        let blob = "QUJD".repeat(300);
        let r = redactor();
        let _ = r.text(&format!("{key} then {blob}"));
        let _ = r.json(&json!({"password": "Tr0ub4dor&3x".repeat(12)}));
        let counts = r.counts();
        assert!(counts.contains(&("private-key", 1)), "{counts:?}");
        assert!(counts.contains(&("data", 1)), "{counts:?}");
        assert!(counts.contains(&("field", 1)), "{counts:?}");
    }

    #[test]
    fn plain_text_counts_nothing() {
        let r = redactor();
        let _ = r.text("just a normal sentence about routing tables");
        assert!(r.counts().is_empty());
    }

    #[test]
    fn custom_patterns_are_bounded() {
        let many = vec!["x+".to_string(); MAX_CUSTOM_PATTERNS + 1];
        let error = Redactor::new(&many)
            .err()
            .expect("too many patterns")
            .to_string();
        assert!(error.contains("at most"), "{error}");

        let long = vec!["x".repeat(MAX_PATTERN_CHARS + 1)];
        let error = Redactor::new(&long)
            .err()
            .expect("a too-long pattern")
            .to_string();
        assert!(error.contains("too long"), "{error}");

        let at_limit = vec!["x".repeat(MAX_PATTERN_CHARS)];
        assert!(Redactor::new(&at_limit).is_ok());
        let exactly = vec!["x+".to_string(); MAX_CUSTOM_PATTERNS];
        assert!(Redactor::new(&exactly).is_ok());
    }
}
