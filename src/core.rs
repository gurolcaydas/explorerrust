//! Platform-independent logic: text matching, sorting and formatting.
//! Kept free of Windows calls so it can be tested anywhere.

use std::cmp::Ordering;

/// Folds a character for matching, so that case, accents common in Turkish and
/// the dotted/dotless i never stop a search from finding something.
fn fold_char(c: char) -> Option<char> {
    Some(match c {
        'I' | 'İ' | 'ı' | 'î' | 'Î' => 'i',
        'ş' | 'Ş' => 's',
        'ğ' | 'Ğ' => 'g',
        'ü' | 'Ü' | 'û' | 'Û' => 'u',
        'ö' | 'Ö' => 'o',
        'ç' | 'Ç' => 'c',
        'â' | 'Â' => 'a',
        '\u{300}'..='\u{36f}' => return None, // combining accents
        c if c.is_ascii() => c.to_ascii_lowercase(),
        c => c.to_lowercase().next().unwrap_or(c),
    })
}

pub fn fold_into(s: &str, out: &mut String) {
    out.clear();
    out.extend(s.chars().filter_map(fold_char));
}

pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    fold_into(s, &mut out);
    out
}

/// Scores a folded name against folded query words. None means no match; higher is better.
pub fn score(words: &[&str], name: &str) -> Option<i32> {
    if words.is_empty() {
        return Some(0);
    }
    let mut total = 0;
    for w in words {
        total += match name.find(w) {
            Some(0) if name.len() == w.len() => 1000,
            Some(0) => 800,
            Some(_) if starts_a_word(name, w) => 600,
            Some(_) => 300,
            None if w.len() >= 2 && initials_match(name, w) => 500,
            None => return None,
        };
    }
    Some(total / words.len() as i32 - (name.chars().count() as i32).min(200))
}

fn starts_a_word(name: &str, w: &str) -> bool {
    name.match_indices(w)
        .any(|(i, _)| name[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric()))
}

/// "vsc" matches "visual studio code".
fn initials_match(name: &str, w: &str) -> bool {
    let initials: String = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|p| p.chars().next())
        .collect();
    initials.starts_with(w)
}

/// Orders names the way people expect: "file2" before "file10", ignoring case.
/// Always a consistent total order.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (fa, fb) = (fold(a), fold(b));
    let (mut x, mut y) = (fa.as_str(), fb.as_str());
    loop {
        match (x.chars().next(), y.chars().next()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (na, ra) = take_number(x);
                let (nb, rb) = take_number(y);
                let o = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
                if o != Ordering::Equal {
                    return o;
                }
                (x, y) = (ra, rb);
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x = &x[c.len_utf8()..];
                y = &y[d.len_utf8()..];
            }
        }
    }
}

fn take_number(s: &str) -> (&str, &str) {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    (s[..end].trim_start_matches('0'), &s[end..])
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    // 1023.95 rather than 1024, so rounding never shows "1024.0 KB".
    while v >= 1023.95 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// Explains why a file name is not allowed on Windows, if it isn't.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("The name can't be empty.");
    }
    if name.chars().any(|c| "\\/:*?\"<>|".contains(c) || (c as u32) < 32) {
        return Some("A name can't contain any of these: \\ / : * ? \" < > |");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("A name can't end with a dot or a space.");
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    device.then_some("That name is reserved by Windows.")
}

/// "New folder", then "New folder (2)", and so on.
pub fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base} ({n})")).find(|n| !taken(n)).unwrap()
}

/// Splits "notepad C:\a.txt" or "\"C:\My App\x.exe\" /s" into program and arguments.
pub fn split_command(s: &str) -> (&str, &str) {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (&rest[..end], rest[end + 1..].trim_start());
        }
    }
    match s.split_once(char::is_whitespace) {
        Some((a, b)) => (a, b.trim_start()),
        None => (s, ""),
    }
}

/// Fills a file into a registered open command such as `"C:\\App\\a.exe" /open "%1"`.
/// Returns the program and its arguments.
pub fn fill_command(command: &str, file: &str) -> Option<(String, String)> {
    let command = command.trim();
    let (program, rest) = if command.starts_with('"') {
        let (p, r) = split_command(command);
        (p.to_string(), r)
    } else {
        // Some programs register a path with spaces but without quotes.
        let end = command.to_ascii_lowercase().find(".exe").map(|i| i + 4).or_else(|| command.find(' '));
        let (p, r) = command.split_at(end.unwrap_or(command.len()));
        (p.to_string(), r.trim_start())
    };
    let mut args = String::new();
    let mut used = false;
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('%', Some('1' | 'l' | 'L' | 'v' | 'V' | 'u' | 'U')) => {
                chars.next();
                let quoted = args.ends_with('"') && chars.peek() == Some(&'"');
                let quote = !quoted && file.contains(' ');
                args.push_str(&if quote { format!("\"{file}\"") } else { file.to_string() });
                used = true;
            }
            ('%', Some('*' | '0' | '2'..='9')) => _ = chars.next(),
            _ => args.push(c),
        }
    }
    let program = if matches!(program.as_str(), "%1" | "%L" | "%l") {
        used = true; // a program or batch file that opens itself
        file.to_string()
    } else {
        program
    };
    if !used {
        args = format!("{} \"{file}\"", args.trim_end());
    }
    (!program.is_empty()).then(|| (program, args.trim().to_string()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// What the list shows; a relative path in search results.
    pub name: String,
    pub path: std::path::PathBuf,
    pub is_dir: bool,
    pub hidden: bool,
    pub size: u64,
    /// Windows FILETIME ticks, 0 when unknown.
    pub modified: u64,
    pub kind: String,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SortKey {
    Name,
    Modified,
    Kind,
    Size,
}

pub fn sort_entries(v: &mut [Entry], key: SortKey, descending: bool) {
    v.sort_by(|a, b| {
        // Folders stay on top whichever way the list is sorted.
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let o = match key {
                SortKey::Name => Ordering::Equal,
                SortKey::Modified => a.modified.cmp(&b.modified),
                SortKey::Kind => natural_cmp(&a.kind, &b.kind),
                SortKey::Size => a.size.cmp(&b.size),
            }
            .then_with(|| natural_cmp(&a.name, &b.name));
            if descending { o.reverse() } else { o }
        })
    });
}

/// A compact file-name index. Each item stores only its own name and its parent.
#[derive(Default)]
pub struct FileIndex {
    items: Vec<Item>,
}

struct Item {
    parent: u32,
    is_dir: bool,
    name: Box<str>,
}

pub const NO_PARENT: u32 = u32::MAX;

impl FileIndex {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn add(&mut self, parent: u32, name: &str, is_dir: bool) -> u32 {
        self.items.push(Item { parent, is_dir, name: name.into() });
        (self.items.len() - 1) as u32
    }

    pub fn path(&self, i: u32) -> String {
        let mut parts = Vec::new();
        let mut at = i;
        while at != NO_PARENT {
            let it = &self.items[at as usize];
            parts.push(&*it.name);
            at = it.parent;
        }
        let mut out = String::new();
        for p in parts.iter().rev() {
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(p);
        }
        out
    }

    /// Best matches first. Returns None if `cancelled` says a newer query has arrived.
    pub fn search(&self, query: &str, limit: usize, cancelled: impl Fn() -> bool) -> Option<Vec<(String, bool)>> {
        let q = fold(query);
        let words: Vec<&str> = q.split_whitespace().collect();
        if words.is_empty() {
            return Some(Vec::new());
        }
        let mut buf = String::new();
        let mut hits: Vec<(i32, u32)> = Vec::new();
        for (i, it) in self.items.iter().enumerate() {
            if i % 8192 == 0 && cancelled() {
                return None;
            }
            if it.parent == NO_PARENT {
                continue;
            }
            fold_into(&it.name, &mut buf);
            if let Some(s) = score(&words, &buf) {
                hits.push((-s - if it.is_dir { 5 } else { 0 }, i as u32));
            }
        }
        if hits.len() > limit {
            hits.select_nth_unstable(limit);
            hits.truncate(limit);
        }
        hits.sort_unstable();
        Some(hits.into_iter().map(|(_, i)| (self.path(i), self.items[i as usize].is_dir)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, n: &str) -> Option<i32> {
        let q = fold(q);
        score(&q.split_whitespace().collect::<Vec<_>>(), &fold(n))
    }

    #[test]
    fn turkish_letters_match_plain_typing() {
        assert_eq!(fold("IĞDIR İŞÇİ Öğün"), "igdir isci ogun");
        assert!(s("istanbul", "İSTANBUL.pdf").is_some());
        assert!(s("ISPARTA", "ısparta notları.txt").is_some());
        assert_eq!(fold("i\u{307}"), "i");
    }

    #[test]
    fn ranking() {
        let exact = s("word", "Word").unwrap();
        let prefix = s("word", "WordPad").unwrap();
        let word = s("word", "Microsoft Word").unwrap();
        let inner = s("word", "Password").unwrap();
        assert!(exact > prefix && prefix > word && word > inner);
        assert!(s("vsc", "Visual Studio Code").is_some());
        assert!(s("code visual", "Visual Studio Code").is_some());
        assert!(s("xyz", "Visual Studio Code").is_none());
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["file10", "File2", "file1", "file02", "çam", "dal", "file"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["çam", "dal", "file", "file1", "File2", "file02", "file10"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(human_size(5 << 30), "5.0 GB");
    }

    #[test]
    fn names() {
        assert!(name_problem("notes.txt").is_none());
        assert!(name_problem("console.log").is_none());
        for bad in ["", "a/b", "a\\b", "x?", "nul.txt", "COM1", "end.", "end "] {
            assert!(name_problem(bad).is_some(), "{bad:?}");
        }
        assert_eq!(unique_name("New folder", |n| n == "New folder"), "New folder (2)");
    }

    #[test]
    fn commands() {
        assert_eq!(split_command("notepad a b.txt"), ("notepad", "a b.txt"));
        assert_eq!(split_command("\"C:\\My App\\x.exe\" /s"), ("C:\\My App\\x.exe", "/s"));
        assert_eq!(split_command("cmd"), ("cmd", ""));
    }

    #[test]
    fn open_commands() {
        let f = |c| fill_command(c, "D:\\My Docs\\a.txt").unwrap();
        let ok = |p: &str, a: &str| (p.to_string(), a.to_string());
        assert_eq!(f("C:\\W\\NOTEPAD.EXE %1"), ok("C:\\W\\NOTEPAD.EXE", "\"D:\\My Docs\\a.txt\""));
        assert_eq!(f("\"C:\\A b\\x.exe\" --one -- \"%1\""), ok("C:\\A b\\x.exe", "--one -- \"D:\\My Docs\\a.txt\""));
        assert_eq!(f("C:\\A b\\x.exe /n \"%L\" %*"), ok("C:\\A b\\x.exe", "/n \"D:\\My Docs\\a.txt\""));
        assert_eq!(f("\"%1\" %*"), ok("D:\\My Docs\\a.txt", ""));
        assert_eq!(f("\"C:\\v.exe\""), ok("C:\\v.exe", "\"D:\\My Docs\\a.txt\""));
    }

    #[test]
    fn folders_stay_first_when_descending() {
        let e = |n: &str, d, size| Entry {
            name: n.into(), path: n.into(), is_dir: d, hidden: false, size, modified: 0, kind: String::new(),
        };
        let mut v = vec![e("a", false, 1), e("z", true, 0), e("b", false, 9)];
        sort_entries(&mut v, SortKey::Size, true);
        assert_eq!(v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["z", "b", "a"]);
    }

    #[test]
    fn index_paths_and_search() {
        let mut ix = FileIndex::default();
        let c = ix.add(NO_PARENT, "C:\\", true);
        let u = ix.add(c, "Users", true);
        ix.add(u, "Fatura Ağustos.pdf", false);
        ix.add(u, "readme.md", false);
        let r = ix.search("agustos", 10, || false).unwrap();
        assert_eq!(r, [("C:\\Users\\Fatura Ağustos.pdf".to_string(), false)]);
        assert!(ix.search("a", 10, || true).is_none());
        assert_eq!(ix.search("e", 1, || false).unwrap().len(), 1);
    }
}
