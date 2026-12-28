//! Rules behind undo, batch rename and updates, free of Windows calls so they can be tested anywhere.

use crate::core::name_problem;
use std::collections::HashMap;

/// What the Recycle Bin noted about one deleted item: where it was and when it went (FILETIME ticks).
pub fn parse_bin_info(b: &[u8]) -> Option<(String, u64)> {
    let n = |at: usize| b.get(at..at + 8).map(|v| u64::from_le_bytes(v.try_into().unwrap()));
    let start = match n(0)? {
        1 => 24, // Windows 7 and 8: a fixed-size name
        2 => 28, // Windows 10: the length comes first
        _ => return None,
    };
    let wide: Vec<u16> = b.get(start..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    (!wide.is_empty()).then(|| (String::from_utf16_lossy(&wide), n(16).unwrap_or(0)))
}

/// How a batch of files should be named. In the pattern `*` is the old name and `#`, `##`… a number.
#[derive(Clone, Default)]
pub struct RenameRule {
    pub pattern: String,
    pub find: String,
    pub replace: String,
    pub start: u32,
}

/// Works out the new name of every file, keeping extensions. An error says why a name can't be used.
/// `taken` tells whether a name belongs to something outside the batch.
pub fn plan_rename(old: &[(String, bool)], rule: &RenameRule, taken: impl Fn(usize, &str) -> bool) -> Vec<Result<String, &'static str>> {
    let names: Vec<String> = old
        .iter()
        .enumerate()
        .map(|(i, (name, is_dir))| {
            let (stem, ext) = match name.rsplit_once('.') {
                Some((s, _)) if !is_dir && !s.is_empty() => name.split_at(s.len()),
                _ => (name.as_str(), ""),
            };
            let stem = if rule.find.is_empty() { stem.to_string() } else { stem.replace(&rule.find, &rule.replace) };
            let mut out = String::new();
            let mut rest = rule.pattern.as_str();
            while let Some(c) = rest.chars().next() {
                let hashes = rest.len() - rest.trim_start_matches('#').len();
                if hashes > 0 {
                    out += &format!("{:0hashes$}", rule.start as usize + i);
                    rest = &rest[hashes..];
                } else {
                    if c == '*' {
                        out += &stem;
                    } else {
                        out.push(c);
                    }
                    rest = &rest[c.len_utf8()..];
                }
            }
            out + ext
        })
        .collect();
    let mut count: HashMap<String, usize> = HashMap::new();
    for n in &names {
        *count.entry(n.to_lowercase()).or_default() += 1;
    }
    names
        .into_iter()
        .enumerate()
        .map(|(i, n)| match name_problem(&n) {
            Some(p) => Err(p),
            None if count[&n.to_lowercase()] > 1 => Err("Two files would get this name"),
            None if taken(i, &n) => Err("Something else already has this name"),
            None => Ok(n),
        })
        .collect()
}

/// Whether version `a` ("v0.10.1") is later than `b`.
pub fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Option<Vec<u32>> { v.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect() };
    match (parts(a), parts(b)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// The version, download address and SHA-256 in GitHub's description of a release.
pub fn parse_release(json: &[u8], home: &str) -> Option<(String, String, String)> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let version = v["tag_name"].as_str()?.trim_start_matches('v').to_string();
    let a = v["assets"].as_array()?.iter().find(|a| {
        a["name"].as_str().is_some_and(|n| n.starts_with("ExplorerRust") && n.ends_with(".zip"))
    })?;
    let url = a["browser_download_url"].as_str().filter(|u| u.starts_with(home))?;
    let hash = a["digest"].as_str()?.strip_prefix("sha256:").filter(|h| h.len() == 64)?;
    Some((version, url.to_string(), hash.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycle_bin_notes() {
        let wide = |s: &str| s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let mut b = [2u64, 1234, 99].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        b.extend(9u32.to_le_bytes());
        b.extend(wide("C:\\ş.txt"));
        assert_eq!(parse_bin_info(&b), Some(("C:\\ş.txt".into(), 99)));
        let mut b = [1u64, 1234, 98].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        b.extend(wide("D:\\a"));
        b.resize(544, 0);
        assert_eq!(parse_bin_info(&b), Some(("D:\\a".into(), 98)));
        assert_eq!(parse_bin_info(b"junk"), None);
    }

    #[test]
    fn batch_names() {
        let old = [("a.jpg".to_string(), false), ("b.c.jpg".into(), false), ("d.x".into(), true)];
        let go = |pattern: &str, find: &str, replace: &str, start| {
            let r = RenameRule { pattern: pattern.into(), find: find.into(), replace: replace.into(), start };
            plan_rename(&old, &r, |_, n| n == "taken.jpg")
        };
        let ok = |v: &[&str]| v.iter().map(|s| Ok(s.to_string())).collect::<Vec<_>>();
        assert_eq!(go("*", "", "", 1), ok(&["a.jpg", "b.c.jpg", "d.x"]));
        assert_eq!(go("Tatil ##", "", "", 9), ok(&["Tatil 09.jpg", "Tatil 10.jpg", "Tatil 11"]));
        assert_eq!(go("#-*", ".", "_", 1), ok(&["1-a.jpg", "2-b_c.jpg", "3-d_x"]));
        assert!(go("x", "", "", 1)[0].is_err() && go("x", "", "", 1)[2].is_ok());
        assert!(go("*?", "", "", 1).iter().all(|r| r.is_err()));
        assert!(go("*", "a", "taken", 1)[0].is_err());
    }

    #[test]
    fn releases() {
        assert!(newer("v0.10.0", "0.9.9") && !newer("0.4.0", "0.4.0") && !newer("junk", "0.1.0"));
        let h = "a".repeat(64);
        let j = format!(
            r#"{{"tag_name":"v1.2.0","assets":[{{"name":"src.zip"}},{{"name":"ExplorerRust-1.2.0.zip","digest":"sha256:{h}","browser_download_url":"https://github.com/x/y.zip"}}]}}"#
        );
        assert_eq!(parse_release(j.as_bytes(), "https://github.com/x/"), Some(("1.2.0".into(), "https://github.com/x/y.zip".into(), h)));
        assert_eq!(parse_release(j.as_bytes(), "https://github.com/z/"), None);
        assert_eq!(parse_release(b"{}", ""), None);
    }
}
