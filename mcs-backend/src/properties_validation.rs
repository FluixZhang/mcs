//! Bounded Java Properties parsing shared by configuration writes and launch validation.
//! Diagnostics deliberately never contain input values (including unknown mod settings).
use std::collections::BTreeMap;
use crate::properties_schema::{find_spec, parse_version, validate_enum_value, PropertyType};

pub const MAX_BYTES: usize = 1024 * 1024;
const WORLD_ERROR: &str = "level-name 固定为 world；请在服务配置中恢复为 world 后启动";
const UNICODE_ERROR: &str = "server.properties 包含无效的 Unicode 转义";

fn whitespace(c: char) -> bool { matches!(c, ' ' | '\t' | '\u{000c}') }
fn trim_start(s: &str) -> &str { s.trim_start_matches(whitespace) }

fn natural_lines(content: &str) -> impl Iterator<Item = (&str, bool)> {
    let bytes = content.as_bytes();
    let mut cursor = 0;
    std::iter::from_fn(move || {
        if cursor == bytes.len() { return None; }
        let start = cursor;
        while cursor < bytes.len() && !matches!(bytes[cursor], b'\r' | b'\n') { cursor += 1; }
        let end = cursor;
        let terminated = cursor < bytes.len();
        if terminated {
            let terminator = bytes[cursor];
            cursor += 1;
            if terminator == b'\r' && cursor < bytes.len() && bytes[cursor] == b'\n' { cursor += 1; }
        }
        Some((&content[start..end], terminated))
    })
}
fn hex_quad(chars: &mut std::str::Chars<'_>) -> Result<u16, String> {
    let mut value = 0;
    for _ in 0..4 {
        let digit = chars.next().and_then(|c| c.to_digit(16)).ok_or(UNICODE_ERROR)?;
        value = (value << 4) | digit as u16;
    }
    Ok(value)
}
fn decode(raw: &str) -> Result<String, String> {
    let mut output = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' { output.push(c); continue; }
        match chars.next().ok_or("server.properties 包含不完整的转义")? {
            't' => output.push('\t'), 'n' => output.push('\n'),
            'r' => output.push('\r'), 'f' => output.push('\u{000c}'),
            'u' => {
                let first = hex_quad(&mut chars)?;
                let scalar = match first {
                    0xd800..=0xdbff => {
                        if chars.next() != Some('\\') || chars.next() != Some('u') { return Err(UNICODE_ERROR.into()); }
                        let second = hex_quad(&mut chars)?;
                        if !(0xdc00..=0xdfff).contains(&second) { return Err(UNICODE_ERROR.into()); }
                        0x10000 + ((u32::from(first) - 0xd800) << 10) + (u32::from(second) - 0xdc00)
                    }
                    0xdc00..=0xdfff => return Err(UNICODE_ERROR.into()),
                    _ => u32::from(first),
                };
                output.push(char::from_u32(scalar).ok_or(UNICODE_ERROR)?);
            }
            other => output.push(other), // Java drops the slash in unrecognized escapes.
        }
    }
    Ok(output)
}
fn split_entry(line: &str) -> (&str, &str) {
    let mut escaped = false;
    for (index, c) in line.char_indices() {
        if escaped { escaped = false; continue; }
        if c == '\\' { escaped = true; continue; }
        if c == '=' || c == ':' || whitespace(c) {
            let mut value = &line[index + c.len_utf8()..];
            if whitespace(c) {
                value = trim_start(value);
                if value.starts_with(['=', ':']) { value = &value[1..]; }
            }
            return (&line[..index], trim_start(value));
        }
    }
    (line, "")
}
fn insert(map: &mut BTreeMap<String, String>, line: &str) -> Result<(), String> {
    let (key, value) = split_entry(line);
    map.insert(decode(key)?, decode(value)?);
    Ok(())
}

/// Parse UTF-8 input; separators precede escape decoding, duplicate decoded keys use the last value.
/// Java permits isolated UTF-16 surrogates; these cannot be represented losslessly in Rust and fail closed.
pub fn parse(content: &str) -> Result<BTreeMap<String, String>, String> {
    if content.len() > MAX_BYTES { return Err("server.properties 超过 1 MiB 限制".into()); }
    if content.contains('\0') { return Err("server.properties 包含 NUL 字节".into()); }
    let mut map = BTreeMap::new();
    let mut logical = String::new();
    let mut continuing = false;
    for (line, terminated) in natural_lines(content) {
        let part = trim_start(line);
        if !continuing {
            logical.clear();
            if part.is_empty() || part.starts_with(['#', '!']) { continue; }
        }
        logical.push_str(part);
        if part.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1 {
            logical.pop();
            if terminated { continuing = true; continue; }
            // Java drops an unmatched final backslash at EOF.
            insert(&mut map, &logical)?;
            logical.clear();
            continuing = false;
            continue;
        }
        continuing = false;
        if !logical.is_empty() { insert(&mut map, &logical)?; }
        logical.clear();
    }
    if continuing && !logical.is_empty() { insert(&mut map, &logical)?; }
    Ok(map)
}
fn check_world(map: &BTreeMap<String, String>) -> Result<(), String> {
    match map.get("level-name") {
        None => Ok(()),
        Some(value) if value == "world" => Ok(()),
        Some(_) => Err(WORLD_ERROR.into()),
    }
}
pub fn world_is_default(content: &str) -> Result<(), String> { check_world(&parse(content)?) }

/// Validate effective known fields, not obsolete spelling/duplicate lines. Unknown mod keys are allowed.
/// Do not silently trim numbers/booleans: Java would otherwise fall back to different defaults.
pub fn validate(content: &str, mc_version: &str) -> Result<(), String> {
    let map = parse(content)?;
    check_world(&map)?;
    let version = parse_version(mc_version).unwrap_or((u32::MAX, 0, 0));
    for (key, value) in &map {
        let Some(spec) = find_spec(key) else { continue; };
        let error = match spec.ty {
            PropertyType::Bool => (!value.eq_ignore_ascii_case("true") && !value.eq_ignore_ascii_case("false"))
                .then(|| "必须是 true 或 false，不能带尾随空白".to_string()),
            PropertyType::Int => match value.parse::<i64>() {
                Err(_) => Some("必须是整数，不能带尾随空白".to_string()),
                Ok(number) if spec.min.is_some_and(|min| number < min) => Some(format!("不能小于 {}", spec.min.unwrap())),
                Ok(number) if spec.max.is_some_and(|max| number > max) => Some(format!("不能大于 {}", spec.max.unwrap())),
                Ok(_) => None,
            },
            PropertyType::Enum if value.trim() != value => Some("枚举值不能带首尾空白".into()),
            PropertyType::Enum => validate_enum_value(spec, version, value).err(),
            PropertyType::String => None,
        };
        if let Some(reason) = error { return Err(format!("server.properties 的 {}：{reason}", spec.key)); }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn java_separators_whitespace_comments_and_escapes() {
        let map = parse(" #ignored\\\r\n !ignored\ra=1\nb:2\r\nc \t:\u{000c}3\nbare\n=empty\nf==literal\n\\u006b\\=x=\\t\\n\\r\\f\\\\\\q\n\u{2003}key=value").unwrap();
        assert_eq!(map["a"], "1"); assert_eq!(map["b"], "2"); assert_eq!(map["c"], "3");
        assert_eq!(map["bare"], ""); assert_eq!(map[""], "empty"); assert_eq!(map["f"], "=literal");
        assert_eq!(map["k=x"], "\t\n\r\u{000c}\\q"); assert_eq!(map["\u{2003}key"], "value");
        assert!(!map.contains_key("ignored"));
    }
    #[test]
    fn continuations_and_last_decoded_key_win() {
        for nl in ["\n", "\r", "\r\n"] {
            let text = format!("level-name=other{nl}level-\\{nl} name=\\u00\\{nl} 77orld");
            assert_eq!(parse(&text).unwrap()["level-name"], "world");
            assert!(world_is_default(&text).is_ok());
        }
        assert_eq!(parse("a=x\\\n #y\\\n !z").unwrap()["a"], "x#y!z");
        assert_eq!(parse("a=x\\\\\nb=2").unwrap()["a"], "x\\");
        assert_eq!(parse("a=x\\\\\\\n y").unwrap()["a"], "x\\y");
        assert_eq!(parse("a=x\\").unwrap()["a"], "x");
        assert_eq!(parse("a=x\\\n").unwrap()["a"], "x");
        assert_eq!(parse(r"a=\\u0077orld").unwrap()["a"], r"\u0077orld");
    }
    #[test]
    fn unicode_and_invalid_inputs_never_leak_values() {
        assert_eq!(parse(r"\uD83D\uDE00=你好\uD83D\uDE80").unwrap()["😀"], "你好🚀");
        for suffix in [r"\u", r"\u123", r"\uXXXX", r"\uu0041", r"\uD800", r"\uDC00", r"\uD800\u0041", "\0"] {
            let error = parse(&format!("password=DO_NOT_LEAK{suffix}")).unwrap_err();
            assert!(!error.contains("DO_NOT_LEAK")); assert!(!error.contains("password"));
        }
        assert!(parse(&format!("#{}", "x".repeat(MAX_BYTES - 1))).is_ok());
        assert!(parse(&"x".repeat(MAX_BYTES + 1)).is_err());
    }
    #[test]
    fn world_rule_is_exact_and_checks_effective_java_value() {
        for text in ["", "!comment", "mod.key=anything", "level-name world", "level-name:world", r"level\u002dname=\u0077orld", "level-name=other\nlevel\\u002dname=world"] {
            assert!(world_is_default(text).is_ok(), "{text:?}");
        }
        for text in ["level-name", "level-name=", "level-name=World", "level-name=world ", r"level-name=\ world", r"level-name=world\n", "level-name=world\nlevel\\u002dname=DO_NOT_LEAK"] {
            assert_eq!(world_is_default(text).unwrap_err(), WORLD_ERROR);
        }
    }
    #[test]
    fn known_types_ranges_and_versioned_enums_but_unknown_mod_keys_allowed() {
        assert!(validate("level-name=world\nserver-port=25565\nonline-mode=true\nmotd=Hello\\nWorld\nmod.setting=anything", "1.20.4").is_ok());
        assert!(validate("gamemode=0\ndifficulty=2\nlevel-type=DEFAULT", "1.7.10").is_ok());
        assert!(validate("level-type=example:custom", "1.20.4").is_ok());
        assert!(validate("mod.setting=anything", "snapshot").is_ok());
        for (key, value) in [("server-port", "65536"), ("server-port", "0"), ("server-port", "25565 "), ("server-port", "DO_NOT_LEAK"), ("online-mode", "trueevil"), ("online-mode", "true "), ("difficulty", "DO_NOT_LEAK")] {
            let error = validate(&format!("{key}={value}"), "1.20.4").unwrap_err();
            assert!(error.contains(key)); assert!(!error.contains("DO_NOT_LEAK"));
        }
        assert!(validate("server-port=invalid\nserver\\u002dport=25565", "1.20.4").is_ok());
    }
}
