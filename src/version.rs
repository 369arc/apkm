//! Version extraction and comparison for release tags / installed version names.

use std::cmp::Ordering;

use regex::Regex;

pub const DEFAULT_VERSION_REGEX: &str = r"^[vV]?(\d+(?:\.\d+)*)";

/// Apply the catalog `version_regex` to text. Uses capture group 1 when present,
/// otherwise the whole match. Returns `None` when there is no match.
pub fn extract_release_version(re: &Regex, text: &str) -> Option<String> {
    let caps = re.captures(text)?;
    let m = if caps.len() > 1 {
        caps.get(1).or_else(|| caps.get(0))?
    } else {
        caps.get(0)?
    };
    Some(m.as_str().to_string())
}

/// Parse a leading dotted numeric version, tolerating a leading `v`/`V` and
/// trailing suffixes (e.g. `13.6.0.r1086.2650830c` -> `[13, 6, 0]`).
pub fn parse_numeric_version(s: &str) -> Option<Vec<u64>> {
    let t = s.trim();
    let t = t
        .strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t);
    let bytes = t.as_bytes();
    let mut i = 0;
    let mut parts: Vec<u64> = Vec::new();
    loop {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let n: u64 = t[start..i].parse().ok()?;
        parts.push(n);
        if i < bytes.len() && bytes[i] == b'.' {
            // Only continue if a digit follows the dot.
            if i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
                i += 1;
                continue;
            }
        }
        break;
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

pub fn cmp_numeric(a: &[u64], b: &[u64]) -> Ordering {
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

/// Canonical string for a numeric tuple: trailing zero components removed,
/// keeping at least one component.
pub fn normalize_numeric(parts: &[u64]) -> String {
    let mut end = parts.len();
    while end > 1 && parts[end - 1] == 0 {
        end -= 1;
    }
    parts[..end]
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(".")
}

/// Parse a version string and normalize it for display/comparison.
pub fn normalize_version_str(s: &str) -> Option<String> {
    parse_numeric_version(s).map(|p| normalize_numeric(&p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_default_regex() {
        let re = Regex::new(DEFAULT_VERSION_REGEX).unwrap();
        assert_eq!(
            extract_release_version(&re, "v14.2.1").as_deref(),
            Some("14.2.1")
        );
        assert_eq!(
            extract_release_version(&re, "V0.9.0").as_deref(),
            Some("0.9.0")
        );
        assert_eq!(
            extract_release_version(&re, "1.3.3").as_deref(),
            Some("1.3.3")
        );
        assert_eq!(extract_release_version(&re, "release-1"), None);
        assert_eq!(extract_release_version(&re, "v1").as_deref(), Some("1"));
    }

    #[test]
    fn extract_without_group() {
        let re = Regex::new(r"\d+\.\d+").unwrap();
        assert_eq!(
            extract_release_version(&re, "app-v1.2-beta").as_deref(),
            Some("1.2")
        );
    }

    #[test]
    fn numeric_parsing() {
        assert_eq!(
            parse_numeric_version("13.6.0.r1086.2650830c"),
            Some(vec![13, 6, 0])
        );
        assert_eq!(parse_numeric_version("v1.2"), Some(vec![1, 2]));
        assert_eq!(parse_numeric_version("1."), Some(vec![1]));
        assert_eq!(parse_numeric_version("abc"), None);
        assert_eq!(parse_numeric_version(""), None);
        assert_eq!(parse_numeric_version("v"), None);
        assert_eq!(parse_numeric_version("0.118.3"), Some(vec![0, 118, 3]));
    }

    #[test]
    fn comparisons() {
        let a = parse_numeric_version("1.2").unwrap();
        let b = parse_numeric_version("1.2.0").unwrap();
        assert_eq!(cmp_numeric(&a, &b), Ordering::Equal);
        let c = parse_numeric_version("1.10.0").unwrap();
        assert_eq!(cmp_numeric(&a, &c), Ordering::Less);
        let d = parse_numeric_version("14.2.1").unwrap();
        let e = parse_numeric_version("14.2.0").unwrap();
        assert_eq!(cmp_numeric(&d, &e), Ordering::Greater);
    }

    #[test]
    fn normalization() {
        assert_eq!(normalize_version_str("1.2.0").as_deref(), Some("1.2"));
        assert_eq!(normalize_version_str("v1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(normalize_version_str("0.0"), Some("0".into()));
        assert_eq!(normalize_version_str("beta"), None);
    }
}
