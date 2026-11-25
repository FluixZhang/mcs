//! Read structural source marks, never serialize the user's document. Only plain,
//! standalone managed keys/scalars are editable. Other value styles are opaque.
use super::{Error, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use yaml_rust2::{
    parser::{Event, Parser},
    scanner::{Marker, TScalarStyle},
};

const KEYS: &[&[&str]] = &[
    &["settings", "debug-mode"],
    &["settings", "update-checker"],
    &["settings", "internal-webserver", "enabled"],
];
fn invalid() -> Error {
    Error(422, "配置格式不支持安全修改，请检查 squaremap/config.yml")
}
type Events<'a> = Parser<std::str::Chars<'a>>;
fn next(p: &mut Events<'_>) -> Result<(Event, Marker)> {
    p.next_token().map_err(|_| invalid())
}
struct Entry {
    line: usize,
    node: Node,
}
enum Node {
    Map(BTreeMap<String, Entry>),
    Bool(bool),
    Other,
}
fn node(p: &mut Events<'_>, e: Event, depth: usize) -> Result<Node> {
    if depth > 48 {
        return Err(invalid());
    }
    match e {
        Event::MappingStart(0, None) => {
            let mut map = BTreeMap::new();
            loop {
                let (key, mark) = next(p)?;
                if key == Event::MappingEnd {
                    break;
                }
                let Event::Scalar(key, _, 0, None) = key else {
                    return Err(invalid());
                };
                if key == "<<" || map.contains_key(&key) {
                    return Err(invalid());
                }
                let (val, _) = next(p)?;
                map.insert(
                    key,
                    Entry {
                        line: mark.line() - 1,
                        node: node(p, val, depth + 1)?,
                    },
                );
            }
            Ok(Node::Map(map))
        }
        Event::SequenceStart(0, None) => {
            loop {
                let (e, _) = next(p)?;
                if e == Event::SequenceEnd {
                    break;
                }
                node(p, e, depth + 1)?;
            }
            Ok(Node::Other)
        }
        Event::Scalar(s, TScalarStyle::Plain, 0, None)
            if matches!(
                s.as_str(),
                "true" | "True" | "TRUE" | "false" | "False" | "FALSE"
            ) =>
        {
            Ok(Node::Bool(s.eq_ignore_ascii_case("true")))
        }
        Event::Scalar(_, _, 0, None) => Ok(Node::Other),
        _ => Err(invalid()), // aliases, explicit tags, anchors, complex or duplicate keys
    }
}
fn parse(src: &str) -> Result<Node> {
    let mut p = Parser::new_from_str(src);
    if next(&mut p)?.0 != Event::StreamStart || next(&mut p)?.0 != Event::DocumentStart {
        return Err(invalid());
    }
    let (e, _) = next(&mut p)?;
    let n = node(&mut p, e, 0)?;
    if next(&mut p)?.0 != Event::DocumentEnd || next(&mut p)?.0 != Event::StreamEnd {
        return Err(invalid());
    }
    Ok(n)
}
// Return byte range and current value of the plain scalar on a simple key line.
fn key_line<'a>(line: &'a str, key: &str) -> Result<(usize, usize, &'a str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let tail = line[indent..]
        .strip_prefix(key)
        .and_then(|s| s.strip_prefix(':'))
        .ok_or_else(invalid)?;
    let val = tail.trim_start_matches([' ', '\t']);
    let start = line.len() - val.len();
    let end = val.find([' ', '\t', '\r', '\n', '#']).unwrap_or(val.len());
    let suffix = val[end..].trim();
    if !suffix.is_empty() && !suffix.starts_with('#') {
        return Err(invalid());
    }
    Ok((indent, start, &val[..end]))
}
fn change(src: &mut String, keys: &[&str], nl: &str) -> Result<Option<bool>> {
    let blank = src
        .lines()
        .all(|l| l.trim().is_empty() || l.trim_start().starts_with('#'));
    let root = if blank {
        Node::Map(BTreeMap::new())
    } else {
        parse(src)?
    };
    let mut current = &root;
    let lines: Vec<_> = src.split_inclusive('\n').collect();
    let mut offsets = Vec::with_capacity(lines.len());
    let mut off = 0;
    for l in &lines {
        offsets.push(off);
        off += l.len();
    }
    let mut parent = None;
    for (i, key) in keys.iter().enumerate() {
        let Node::Map(entries) = current else {
            return Err(invalid());
        };
        if let Some(entry) = entries.get(*key) {
            let l = *lines.get(entry.line).ok_or_else(invalid)?;
            let (indent, start, token) = key_line(l, key)?;
            if i + 1 == keys.len() {
                let Node::Bool(b) = &entry.node else {
                    return Err(invalid());
                };
                if !token.eq_ignore_ascii_case(if *b { "true" } else { "false" }) {
                    return Err(invalid());
                }
                if *b {
                    let start = offsets[entry.line] + start;
                    src.replace_range(start..start + token.len(), "false");
                }
                return Ok(Some(*b));
            }
            if !token.is_empty() {
                return Err(invalid());
            }
            current = &entry.node;
            parent = Some((entry.line, indent));
        } else {
            // Use the actual block indentation. Never infer structure by scanning
            // unparsed YAML (e.g. key-looking lines inside literal strings).
            let first = entries.values().map(|e| e.line).min();
            let indent = if let Some(f) = first {
                let l = lines.get(f).ok_or_else(invalid)?;
                l.len() - l.trim_start_matches(' ').len()
            } else {
                0
            };
            let at = if let Some((line, pindent)) = parent {
                if first.is_none_or(|f| f <= line) || indent <= pindent {
                    return Err(invalid());
                }
                offsets[line] + lines[line].len()
            } else {
                first.map_or(src.len(), |f| offsets[f])
            };
            let mut block = String::new();
            if at > 0 && src.as_bytes()[at - 1] != b'\n' {
                block.push_str(nl);
            }
            for (j, k) in keys[i..].iter().enumerate() {
                block.push_str(&" ".repeat(indent + 2 * j));
                block.push_str(k);
                block.push(':');
                if i + j + 1 == keys.len() {
                    block.push_str(" false");
                }
                block.push_str(nl);
            }
            src.insert_str(at, &block);
            return Ok(None);
        }
    }
    unreachable!()
}
pub(super) fn patch(input: &str) -> Result<(String, Vec<Value>)> {
    const LIMIT: usize = 256 * 1024;
    if input.len() > LIMIT {
        return Err(Error(413, "squaremap 配置过大"));
    }
    super::super::validate_text(input)?;
    let bom = input.starts_with('\u{feff}');
    let mut text = input.strip_prefix('\u{feff}').unwrap_or(input).to_owned();
    let nl = if text.contains('\r') {
        if text.replace("\r\n", "").contains(['\r', '\n']) {
            return Err(invalid());
        }
        "\r\n"
    } else {
        "\n"
    };
    // Other YAML line separators invalidate the line-to-byte index.
    if text.contains(['\u{0085}', '\u{2028}', '\u{2029}']) {
        return Err(invalid());
    }
    let mut changes = vec![];
    for keys in KEYS {
        let before = change(&mut text, keys, nl)?;
        if before != Some(false) {
            changes.push(json!({"key":keys.join("."),"before":before,"after":false}));
        }
    }
    // Also verifies an insertion for the last key and rejects unsupported flow forms.
    for keys in KEYS {
        if change(&mut text, keys, nl)? != Some(false) {
            return Err(invalid());
        }
    }
    if bom {
        text.insert(0, '\u{feff}');
    }
    if text.len() > LIMIT {
        return Err(Error(413, "squaremap 配置过大"));
    }
    Ok((text, changes))
}
