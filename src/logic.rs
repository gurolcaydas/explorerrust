//! Rules behind undo, batch rename and updates, free of Windows calls so they can be tested anywhere.

use crate::core::{fold, name_problem};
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

// ---- ZIP files ----

/// Turns a name from an archive into folder and file names that are safe to create.
/// None for names that try to climb out of the folder they are unpacked into.
pub fn safe_parts(name: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in name.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." {
            return None;
        }
        let clean: String = part.chars().map(|c| if ":*?\"<>|".contains(c) || (c as u32) < 32 { '_' } else { c }).collect();
        let clean = clean.trim_end_matches(['.', ' ']);
        out.push(if name_problem(clean).is_some() { format!("_{clean}") } else { clean.to_string() });
    }
    (!out.is_empty()).then_some(out)
}

// ---- Searching inside files ----

/// The readable text of Word, Excel, PowerPoint and OpenDocument parts: tags go, paragraphs become lines.
pub fn text_of_xml(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 4);
    let mut rest = xml;
    while let Some(at) = rest.find('<') {
        unescape(&rest[..at], &mut out);
        let Some(end) = rest[at..].find('>') else { return out };
        let tag = &rest[at + 1..at + end];
        if matches!(tag, "/w:p" | "/a:p" | "/text:p" | "/text:h" | "/si" | "/is" | "w:br/" | "text:line-break/") {
            out.push('\n');
        } else if matches!(tag, "w:tab/" | "text:tab/" | "text:s/") {
            out.push(' ');
        }
        rest = &rest[at + end + 1..];
    }
    unescape(rest, &mut out);
    out
}

fn unescape(s: &str, out: &mut String) {
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = rest.find(';').filter(|e| *e < 10).and_then(|e| {
            let c = match &rest[1..e] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                n => {
                    let n = n.strip_prefix('#')?;
                    char::from_u32(match n.strip_prefix('x') {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => n.parse().ok()?,
                    })?
                }
            };
            Some((c, e))
        });
        let (c, skip) = known.map_or(('&', 1), |(c, e)| (c, e + 1));
        out.push(c);
        rest = &rest[skip..];
    }
    out.push_str(rest);
}

/// The first line that contains the words (already folded), cut down to the part around them.
pub fn line_with(text: &str, folded: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let f = fold(l);
        let at = f[..f.find(folded)?].chars().count();
        let from = at.saturating_sub(25);
        let cut: String = l.chars().skip(from).take(120).collect();
        Some(format!("{}{}", if from > 0 { "\u{2026}" } else { "" }, cut.trim()))
    })
}

// ---- Placing windows ----

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Zone {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Max,
    /// Wherever the person had put it.
    Free,
    Min,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Arrow {
    Left,
    Right,
    Up,
    Down,
}

/// Left, top, right, bottom of a zone in a screen's free space.
pub fn zone_rect(z: Zone, (l, t, r, b): (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let (x, y) = ((l + r) / 2, (t + b) / 2);
    match z {
        Zone::Left => (l, t, x, b),
        Zone::Right => (x, t, r, b),
        Zone::Top => (l, t, r, y),
        Zone::Bottom => (l, y, r, b),
        Zone::TopLeft => (l, t, x, y),
        Zone::TopRight => (x, t, r, y),
        Zone::BottomLeft => (l, y, x, b),
        Zone::BottomRight => (x, y, r, b),
        Zone::Max | Zone::Free | Zone::Min => (l, t, r, b),
    }
}

/// Where a window goes from here with Win and an arrow, and how many screens to the side.
pub fn next_zone(now: Zone, key: Arrow) -> (Zone, i32) {
    use Zone::*;
    match (key, now) {
        (Arrow::Left, Left) => (Right, -1),
        (Arrow::Left, TopLeft) => (TopRight, -1),
        (Arrow::Left, BottomLeft) => (BottomRight, -1),
        (Arrow::Left, Right) => (Free, 0),
        (Arrow::Left, TopRight) => (TopLeft, 0),
        (Arrow::Left, BottomRight) => (BottomLeft, 0),
        (Arrow::Left, _) => (Left, 0),
        (Arrow::Right, Right) => (Left, 1),
        (Arrow::Right, TopRight) => (TopLeft, 1),
        (Arrow::Right, BottomRight) => (BottomLeft, 1),
        (Arrow::Right, Left) => (Free, 0),
        (Arrow::Right, TopLeft) => (TopRight, 0),
        (Arrow::Right, BottomLeft) => (BottomRight, 0),
        (Arrow::Right, _) => (Right, 0),
        (Arrow::Up, Left) => (TopLeft, 0),
        (Arrow::Up, Right) => (TopRight, 0),
        (Arrow::Up, BottomLeft) => (Left, 0),
        (Arrow::Up, BottomRight) => (Right, 0),
        (Arrow::Up, Min) => (Free, 0),
        (Arrow::Up, _) => (Max, 0),
        (Arrow::Down, Left) => (BottomLeft, 0),
        (Arrow::Down, Right) => (BottomRight, 0),
        (Arrow::Down, TopLeft) => (Left, 0),
        (Arrow::Down, TopRight) => (Right, 0),
        (Arrow::Down, Max | Top) => (Free, 0),
        (Arrow::Down, _) => (Min, 0),
    }
}

/// The largest tiles that fit: how many side by side, and their width. Tiles are 3 high to 4 wide.
pub fn tiles(n: usize, cx: i32, cy: i32, sizes: &[i32]) -> (usize, i32) {
    let fit = |w: i32| ((cx / w).max(1) as usize, (cy / (w * 3 / 4)).max(1) as usize);
    let w = sizes.iter().copied().find(|w| fit(*w).0 * fit(*w).1 >= n).or(sizes.last().copied()).unwrap_or(200);
    (fit(w).0.min(n.max(1)), w)
}

// ---- Calendar ----

pub fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
/// 0 for Monday to 6 for Sunday.
pub fn weekday(year: i32, month: i32, day: i32) -> i32 {
    // Counting from March puts the leap day at the end of the year.
    let (y, m) = if month < 3 { (year - 1, month + 9) } else { (year, month - 3) };
    (y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 + 2) % 7
}
pub fn add_months(year: i32, month: i32, by: i32) -> (i32, i32) {
    let n = (year * 12 + month - 1 + by).clamp(1601 * 12, 9999 * 12 + 11);
    (n / 12, n % 12 + 1)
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

    #[test]
    fn names_from_archives() {
        let v = |s: &str| safe_parts(s).map(|p| p.join("|"));
        assert_eq!(v("a/b\\c.txt"), Some("a|b|c.txt".into()));
        assert_eq!(v("/etc/./x"), Some("etc|x".into()));
        assert_eq!(v("C:/x"), Some("C_|x".into()));
        assert_eq!(v("a/con.txt/b. "), Some("a|_con.txt|b".into()));
        assert_eq!((v("a/../../x"), v("..\\x"), v("/")), (None, None, None));
    }

    #[test]
    fn text_inside_documents() {
        let x = "<w:p><w:r><w:t>Fatura &amp; </w:t></w:r><w:r><w:t>\u{130}rsaliye</w:t></w:r></w:p><w:p><w:t>&#x41;&#66;&bogus</w:t></w:p>";
        assert_eq!(text_of_xml(x), "Fatura & \u{130}rsaliye\nAB&bogus\n");
        assert_eq!(line_with("bir\n  iki \u{130}rsaliye \nx", &fold("irsaliye")), Some("iki \u{130}rsaliye".into()));
        assert_eq!(line_with("bir", "iki"), None);
    }

    #[test]
    fn placing_windows() {
        let screen = (0, 40, 1921, 1080);
        assert_eq!(zone_rect(Zone::TopRight, screen), (960, 40, 1921, 560));
        // Going round with the arrows
        assert_eq!(next_zone(Zone::Free, Arrow::Left), (Zone::Left, 0));
        assert_eq!(next_zone(Zone::Left, Arrow::Up), (Zone::TopLeft, 0));
        assert_eq!(next_zone(Zone::TopLeft, Arrow::Right), (Zone::TopRight, 0));
        assert_eq!(next_zone(Zone::Right, Arrow::Right), (Zone::Left, 1));
        assert_eq!(next_zone(Zone::Max, Arrow::Down), (Zone::Free, 0));
        assert_eq!(next_zone(Zone::Free, Arrow::Down), (Zone::Min, 0));
        assert_eq!(tiles(3, 1000, 700, &[240, 160]), (3, 240));
        assert_eq!(tiles(20, 1000, 700, &[240, 160]), (6, 160));
        assert_eq!(tiles(0, 1000, 700, &[240]), (1, 240));
    }

    #[test]
    fn calendar() {
        assert_eq!((days_in_month(2024, 2), days_in_month(2100, 2), days_in_month(2026, 12)), (29, 28, 31));
        assert_eq!(weekday(2026, 12, 28), 0); // a Monday
        assert_eq!((weekday(2000, 2, 29), weekday(2000, 3, 1)), (1, 2));
        assert_eq!((add_months(2026, 12, 1), add_months(2026, 1, -1)), ((2027, 1), (2025, 12)));
    }
}
