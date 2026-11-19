//! Bounded, instance-relative include globs. Commas are OR; no-slash globs
//! match basenames at any depth. `**` as a whole segment matches zero or more
//! directories; other segments use shell-style `*`, `?` and bracket classes.
use super::*;
use std::ffi::CString;

pub(super) struct Includes(Vec<Vec<CString>>);
impl Includes {
    pub(super) fn parse(input: &str) -> Result<Self, Error> {
        if input.len() > 2048 {
            return Err(Error(400, "include 过长"));
        }
        let mut patterns = Vec::new();
        for pattern in input.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if patterns.len() >= 16 || pattern.len() > 256 {
                return Err(Error(400, "include 模式过多或过长"));
            }
            fs::valid(pattern)?;
            // fnmatch treats unmatched '[' literally; reject it instead so a
            // malformed filter cannot silently appear to have no results.
            let mut chars = pattern.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '[' {
                    if matches!(chars.peek(), Some('!' | '^')) { chars.next(); }
                    if chars.peek() == Some(&']') { chars.next(); }
                    let mut closed = false;
                    for c in chars.by_ref() {
                        if c == ']' { closed = true; break; }
                        if c == '/' { return Err(Error(400, "include 字符组不合法")); }
                    }
                    if !closed { return Err(Error(400, "include 字符组不完整")); }
                }
            }
            patterns.push(pattern.split('/').map(|s| CString::new(s).unwrap()).collect());
        }
        Ok(Self(patterns))
    }

    pub(super) fn is_empty(&self) -> bool { self.0.is_empty() }

    /// Whether any strict descendant of this directory can match. Basename
    /// globs deliberately cannot prune: they apply at every depth. Root-relative
    /// patterns carry a small NFA of viable prefix positions, including **'s
    /// zero-component transition, rather than guessing from a literal prefix.
    pub(super) fn may_descend(&self, path: &str) -> bool {
        if self.is_empty() { return true; }
        let parts: Vec<_> = path.split('/').map(|s| CString::new(s).unwrap()).collect();
        self.0.iter().any(|pattern| {
            if pattern.len() == 1 { return true; }
            let mut active = vec![false; pattern.len() + 1];
            active[0] = true;
            let closure = |active: &mut Vec<bool>| {
                for i in 0..pattern.len() {
                    if active[i] && pattern[i].as_bytes() == b"**" { active[i + 1] = true; }
                }
            };
            closure(&mut active);
            for part in &parts {
                let mut next = vec![false; pattern.len() + 1];
                for i in 0..pattern.len() {
                    if active[i] {
                        if pattern[i].as_bytes() == b"**" { next[i] = true; }
                        else if segment(&pattern[i], part) { next[i + 1] = true; }
                    }
                }
                closure(&mut next);
                active = next;
            }
            active[..pattern.len()].iter().any(|&possible| possible)
        })
    }

    pub(super) fn matches(&self, path: &str) -> bool {
        if self.is_empty() { return true; }
        let parts: Vec<_> = path.split('/').map(|s| CString::new(s).unwrap()).collect();
        self.0.iter().any(|pattern| {
            if pattern.len() == 1 {
                return segment(&pattern[0], parts.last().unwrap());
            }
            // Dynamic programming avoids exponential backtracking with many **.
            let mut matched = vec![false; parts.len() + 1];
            matched[0] = true;
            for p in pattern {
                let mut next = vec![false; parts.len() + 1];
                if p.as_bytes() == b"**" {
                    next[0] = matched[0];
                    for i in 1..=parts.len() { next[i] = matched[i] || next[i - 1]; }
                } else {
                    for i in 1..=parts.len() {
                        next[i] = matched[i - 1] && segment(p, &parts[i - 1]);
                    }
                }
                matched = next;
            }
            matched[parts.len()]
        })
    }
}

fn segment(pattern: &CString, name: &CString) -> bool {
    // Paths have already passed fs::valid. Match one component at a time;
    // fnmatch never traverses the filesystem and never receives user flags.
    unsafe { libc::fnmatch(pattern.as_ptr(), name.as_ptr(), libc::FNM_PATHNAME) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn include_globs_are_root_relative_or_basename_and_or_combined() {
        let include = Includes::parse(" config/**/*.toml, *.json, data/file?.[ch] ").unwrap();
        for path in ["config/root.toml", "config/nested/deep.toml", "root.json", "other/a.json", "data/file1.c"] {
            assert!(include.matches(path), "{path}");
        }
        for path in ["else/config/a.toml", "config/nested/no.txt", "data/file12.c", "data/file1.rs"] {
            assert!(!include.matches(path), "{path}");
        }
        assert!(Includes::parse("config/**").unwrap().matches("config"));
        assert!(Includes::parse("**/config/**").unwrap().matches("a/config/b/c"));
        assert!(Includes::parse(" , ").unwrap().is_empty());
        assert!(Includes::parse("").unwrap().matches("anything"));
    }
    #[test]
    fn include_prefix_pruning_retains_only_possible_descendants() {
        for pattern in ["config/**", "config/**/*.toml", "config/*/settings.json"] {
            let include = Includes::parse(pattern).unwrap();
            assert!(include.may_descend("config"), "{pattern}");
            assert!(include.may_descend("config/nested"), "{pattern}");
            for dir in ["libraries", "world", "unrelated/config", "configs"] {
                assert!(!include.may_descend(dir), "{pattern}: {dir}");
            }
        }
        assert!(!Includes::parse("config/root.toml").unwrap().may_descend("config/nested"));
        assert!(!Includes::parse("config/*/settings.json").unwrap().may_descend("config/a/deeper"));
        assert!(Includes::parse("config/**/settings.json").unwrap().may_descend("config/a/deeper"));
        assert!(Includes::parse("**/config/**").unwrap().may_descend("anywhere/deeper"));
        assert!(Includes::parse("*.json,config/**").unwrap().may_descend("anywhere"));
        assert!(Includes::parse("").unwrap().may_descend("anywhere"));
    }
    #[test]
    fn include_rejects_unsafe_invalid_and_unbounded_patterns() {
        for input in ["/etc/*", "../*", "a/../*", "a\\b", "a//b", "a/[x", "a/[x/y]", "a\0b"] {
            assert!(Includes::parse(input).is_err(), "{input:?}");
        }
        assert!(Includes::parse(&"a".repeat(257)).is_err());
        assert!(Includes::parse(&vec!["a"; 17].join(",")).is_err());
        assert!(Includes::parse(&" ".repeat(2049)).is_err());
    }
}
