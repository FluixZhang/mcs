use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// Value escaping (file format only)
// ---------------------------------------------------------------------------

/// Unescape one Java `.properties` *value* into its logical form. Mirrors
/// `java.util.Properties.load`:
///
/// * `\t` → tab, `\n` → newline, `\r` → carriage return, `\f` → form feed;
/// * `\uXXXX` → the code point (exactly up to four hex digits);
/// * `\\` → `\`, `\:` → `:`, `\=` → `=`, `\ ` → space, and any other
///   backslash followed by a character drops the backslash (e.g. `\#` → `#`);
/// * a dangling trailing backslash is kept literally.
///
/// The leading whitespace after the separator is already removed by the caller
/// (`ParsedFile::parse`), matching the Java rule that a leading space must be
/// written `\ ` to be part of the value.
pub(super) fn unescape_property_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            None => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\u{000C}'),
            Some('u') => {
                let mut hex = String::new();
                while hex.len() < 4 {
                    match chars.peek() {
                        Some(candidate) if candidate.is_ascii_hexdigit() => {
                            hex.push(*candidate);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => out.push(decoded),
                    // Malformed `\u`: keep the sequence verbatim rather than
                    // silently dropping the user's bytes.
                    None => {
                        out.push('\\');
                        out.push('u');
                        out.push_str(&hex);
                    }
                }
            }
            Some(other) => out.push(other),
        }
    }
    out
}

/// Escape a logical value for storage in a `.properties` *value* position. The
/// API's contract is logical values, exactly like `options[].value`; escaping is
/// strictly a file-format concern and matches `java.util.Properties.store` for
/// the characters this platform writes:
///
/// * `\` → `\\`, `:` → `\:`, tab/newline/CR/form-feed → `\t`/`\n`/`\r`/`\f`;
/// * a *leading* space → `\ ` (an interior space stays literal, as Java does for
///   values);
/// * every other character (including `=`, which is only a separator when it is
///   the first unescaped one) is written verbatim.
pub(super) fn escape_property_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for (index, ch) in value.chars().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ':' => out.push_str("\\:"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{000C}' => out.push_str("\\f"),
            ' ' if index == 0 => out.push_str("\\ "),
            _ => out.push(ch),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Parsing / writing
// ---------------------------------------------------------------------------

/// One physical line of the file, with its exact bytes split into `raw` (no line
/// terminator) and `newline`. `key`/`prefix` are `Some` only for an active
/// `key=value` line; `prefix` is everything up to and including the first `=`
/// so a rewrite preserves spacing around the separator.
#[derive(Debug, Clone)]
pub(super) struct ParsedLine {
    pub(super) raw: String,
    pub(super) newline: String,
    pub(super) key: Option<String>,
    pub(super) prefix: Option<String>,
}

/// A parsed `server.properties`: the ordered lines plus the effective value of
/// each key (last occurrence wins, matching Java `Properties`).
#[derive(Debug, Default)]
pub(super) struct ParsedFile {
    pub(super) lines: Vec<ParsedLine>,
    pub(super) values: HashMap<String, String>,
}

impl ParsedFile {
    pub(super) fn parse(content: &str) -> Self {
        let mut lines = Vec::new();
        let mut values = HashMap::new();
        for chunk in content.split_inclusive('\n') {
            let (body, newline) = match chunk.strip_suffix('\n') {
                Some(without_lf) => match without_lf.strip_suffix('\r') {
                    Some(without_crlf) => (without_crlf, "\r\n"),
                    None => (without_lf, "\n"),
                },
                None => (chunk, ""),
            };
            let trimmed = body.trim();
            let (key, prefix) = if trimmed.is_empty() || trimmed.starts_with('#') {
                (None, None)
            } else if let Some(eq) = body.find('=') {
                let candidate = body[..eq].trim();
                if candidate.is_empty() {
                    (None, None)
                } else {
                    let key = candidate.to_string();
                    let after = &body[eq + 1..];
                    // Preserve the exact whitespace between '=' and the value so a
                    // rewrite does not reformat the line.
                    let leading_ws = after.len() - after.trim_start().len();
                    // `values` holds the LOGICAL value; the escape sequences are a
                    // file-format detail resolved here, once, on read.
                    let value = unescape_property_value(after.trim());
                    values.insert(key.clone(), value);
                    (Some(key), Some(body[..eq + 1 + leading_ws].to_string()))
                }
            } else {
                (None, None)
            };
            lines.push(ParsedLine {
                raw: body.to_string(),
                newline: newline.to_string(),
                key,
                prefix,
            });
        }
        // Display effective Java values even for escaped keys, alternate separators and continuations.
        if let Ok(effective) = crate::properties_validation::parse(content) {
            values = effective.into_iter().collect();
        }
        Self { lines, values }
    }
}

/// Rewrite the file applying `updates` in place. Every occurrence of an updated
/// key gets the new value; every other byte is preserved. Absent keys are
/// appended at the end, separated by a newline.
pub(super) fn apply_updates(parsed: &ParsedFile, updates: &[(String, String)]) -> String {
    let mut out = String::new();
    let mut applied: HashSet<&str> = HashSet::new();
    for line in &parsed.lines {
        if let (Some(key), Some(prefix)) = (&line.key, &line.prefix) {
            if let Some((_, value)) = updates.iter().find(|(candidate, _)| candidate == key) {
                out.push_str(prefix);
                out.push_str(&escape_property_value(value));
                out.push_str(&line.newline);
                applied.insert(key.as_str());
                continue;
            }
        }
        out.push_str(&line.raw);
        out.push_str(&line.newline);
    }
    for (key, value) in updates {
        if !applied.contains(key.as_str()) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(key);
            out.push('=');
            out.push_str(&escape_property_value(value));
            out.push('\n');
        }
    }
    out
}

pub(super) fn line_count(content: &str) -> usize {
    content.lines().count()
}
