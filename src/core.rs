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
    /// In the list of duplicates: which set of equal files, and whether it is an extra one.
    pub copy: Option<(u32, bool)>,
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

/// Reads the start of a file as text. None when it doesn't look like text.
pub fn text_of(b: &[u8]) -> Option<String> {
    let wide = |b: &[u8], f: fn([u8; 2]) -> u16| {
        let v: Vec<u16> = b.chunks_exact(2).map(|c| f([c[0], c[1]])).collect();
        String::from_utf16_lossy(&v)
    };
    let s = match b {
        [0xFF, 0xFE, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => wide(rest, u16::from_be_bytes),
        _ if b.contains(&0) || b.starts_with(b"%PDF") => return None,
        _ => match std::str::from_utf8(b) {
            Ok(s) => s.trim_start_matches('\u{feff}').to_string(),
            // Cut off in the middle of a letter
            Err(e) if e.error_len().is_none() => String::from_utf8_lossy(&b[..e.valid_up_to()]).into_owned(),
            // Older Turkish files: Windows-1254 differs from plain Latin in six letters.
            Err(_) => b
                .iter()
                .map(|&c| match c {
                    0xD0 => '\u{11E}', 0xDD => '\u{130}', 0xDE => '\u{15E}',
                    0xF0 => '\u{11F}', 0xFD => '\u{131}', 0xFE => '\u{15F}',
                    c => c as char,
                })
                .collect(),
        },
    };
    let odd = s.chars().filter(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}')).count();
    (!s.trim().is_empty() && odd * 50 <= s.chars().count()).then_some(s)
}

/// Everything the person can change, kept as plain "name=value" lines.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub light: bool,
    /// 0xRRGGBB
    pub accent: u32,
    pub bottom: bool,
    pub win_key: bool,
    pub all_monitors: bool,
    pub own_windows: bool,
    pub previews: bool,
    pub desktop: bool,
    pub desktop_icons: bool,
    pub clipboard: bool,
    pub thumbnails: bool,
    pub preview_pane: bool,
    /// Look for new versions once a day.
    pub updates: bool,
    pub folder_sizes: bool,
    pub alt_tab: bool,
    /// Ctrl+Alt and the number pad place windows.
    pub snap_keys: bool,
    pub notifications: bool,
    /// Our own virtual desktops, while Explorer is closed.
    pub spaces: bool,
    pub pins: Vec<App>,
}

/// An app as the launcher and the taskbar know it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct App {
    pub name: String,
    pub folded: String,
    /// Something the shell can both open and draw an icon for.
    pub target: String,
    /// Its Start menu shortcut, when exactly one has this name.
    pub shortcut: Option<String>,
    /// The program file and arguments behind it. Store apps have none.
    pub program: Option<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            light: false, accent: 0xE2703E, bottom: false, win_key: true, all_monitors: true, own_windows: true,
            previews: true, desktop: true, desktop_icons: true, clipboard: true, thumbnails: false,
            preview_pane: false, updates: true, folder_sizes: false, alt_tab: true, snap_keys: true, notifications: true, spaces: true, pins: Vec::new(),
        }
    }
}

impl Settings {
    fn flags(&mut self) -> [(&'static str, &mut bool); 17] {
        [
            ("light", &mut self.light), ("bottom", &mut self.bottom), ("win_key", &mut self.win_key),
            ("all_monitors", &mut self.all_monitors), ("own_windows", &mut self.own_windows),
            ("previews", &mut self.previews), ("desktop", &mut self.desktop),
            ("desktop_icons", &mut self.desktop_icons), ("clipboard", &mut self.clipboard),
            ("thumbnails", &mut self.thumbnails), ("preview_pane", &mut self.preview_pane), ("updates", &mut self.updates), ("folder_sizes", &mut self.folder_sizes), ("alt_tab", &mut self.alt_tab), ("snap_keys", &mut self.snap_keys),
            ("notifications", &mut self.notifications), ("spaces", &mut self.spaces),
        ]
    }

    /// Unknown or damaged lines are skipped, so an old or edited file never stops the program.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for (name, value) in text.lines().filter_map(|l| l.split_once('=')) {
            let (name, raw, value) = (name.trim(), value, value.trim());
            let mut known = false;
            for (_, flag) in s.flags().into_iter().filter(|f| f.0 == name) {
                *flag = value == "1";
                known = true;
            }
            if known {
                continue;
            }
            if name == "accent" {
                s.accent = u32::from_str_radix(value, 16).ok().filter(|v| *v <= 0xFF_FFFF).unwrap_or(s.accent);
            } else if name == "pin" {
                let p: Vec<&str> = raw.split('\t').collect();
                if let [name, target, shortcut, exe, args] = p[..] {
                    let some = |v: &str| (!v.is_empty()).then(|| v.to_string());
                    s.pins.push(App {
                        name: name.into(), folded: fold(name), target: target.into(), shortcut: some(shortcut),
                        program: some(exe).map(|e| (e, args.to_string())),
                    });
                }
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let mut copy = self.clone();
        let mut out: String = copy.flags().into_iter().map(|(n, v)| format!("{n}={}\n", *v as u8)).collect();
        out += &format!("accent={:06X}\n", self.accent);
        for p in &self.pins {
            let (exe, args) = p.program.clone().unwrap_or_default();
            out += &format!("pin={}\t{}\t{}\t{exe}\t{args}\n", p.name, p.target, p.shortcut.as_deref().unwrap_or(""));
        }
        out
    }
}

/// One tray icon request, as programs send it to the taskbar.
#[derive(Debug, Default, PartialEq)]
pub struct TrayRequest {
    pub action: u32,
    pub window: u32,
    pub id: u32,
    pub guid: Option<[u8; 16]>,
    pub callback: Option<u32>,
    pub icon: Option<u32>,
    pub tip: Option<String>,
    pub hidden: Option<bool>,
    pub balloon: Option<(String, String)>,
    pub version: u32,
}

/// Reads the message behind Shell_NotifyIcon. Window and icon handles are 32 bits wide in it
/// even on 64-bit Windows, and older programs send a shorter version.
pub fn parse_tray(b: &[u8]) -> Option<TrayRequest> {
    let n = |at: usize| b.get(at..at + 4).map(|v| u32::from_le_bytes(v.try_into().unwrap()));
    let s = |at: usize, chars: usize| {
        let end = (at + chars * 2).min(b.len());
        let v: Vec<u16> = b.get(at..end)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Some(String::from_utf16_lossy(&v[..v.iter().position(|c| *c == 0).unwrap_or(v.len())]))
    };
    if n(0)? != 0x3475_3423 {
        return None;
    }
    let flags = n(20)?;
    let on = |bit: u32| flags & bit != 0;
    Some(TrayRequest {
        action: n(4)?,
        window: n(12)?,
        id: n(16)?,
        callback: on(1).then(|| n(24)).flatten(),
        icon: on(2).then(|| n(28)).flatten(),
        tip: if on(4) { s(32, 128) } else { None },
        hidden: if on(8) && n(292).is_some_and(|m| m & 1 != 0) { n(288).map(|v| v & 1 != 0) } else { None },
        balloon: if on(16) { s(812, 64).zip(s(296, 256)) } else { None },
        version: n(808).unwrap_or(0),
        guid: if on(32) { b.get(944..960).map(|v| v.try_into().unwrap()) } else { None },
    })
}

/// Works out sums typed into search: "12,5*4", "(3+4)^2", "200+18%".
/// None when the text isn't a sum. Comma and dot both work as the decimal sign.
pub fn calculate(text: &str) -> Option<String> {
    let has_operator = text.trim_start_matches(['-', ' ']).contains(['+', '-', '*', '/', '^', '%', '\u{d7}', '\u{f7}']);
    if !has_operator || !text.contains(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut p = Sum { s: text.chars().filter(|c| !c.is_whitespace()).collect(), at: 0, depth: 0 };
    let v = p.add()?;
    if p.at != p.s.len() || !v.is_finite() {
        return None;
    }
    let mut out = if v != 0.0 && !(1e-9..1e15).contains(&v.abs()) { format!("{v:e}") } else { format!("{v:.10}") };
    if out.contains('.') && !out.contains('e') {
        out.truncate(out.trim_end_matches('0').trim_end_matches('.').len());
    }
    if out == "-0" {
        out = "0".into();
    }
    Some(if text.contains(',') { out.replace('.', ",") } else { out })
}

struct Sum {
    s: Vec<char>,
    at: usize,
    depth: u32,
}

impl Sum {
    fn eat(&mut self, any: &[char]) -> Option<char> {
        let c = *self.s.get(self.at).filter(|c| any.contains(c))?;
        self.at += 1;
        Some(c)
    }
    fn add(&mut self) -> Option<f64> {
        let mut v = self.multiply()?.0;
        while let Some(op) = self.eat(&['+', '-']) {
            let (mut r, percent) = self.multiply()?;
            if percent {
                r *= v; // "200+18%" adds 18% of 200
            }
            v = if op == '+' { v + r } else { v - r };
        }
        Some(v)
    }
    /// The value, and whether it is a lone percentage.
    fn multiply(&mut self) -> Option<(f64, bool)> {
        let (mut v, mut percent) = self.sign()?;
        while let Some(op) = self.eat(&['*', '/', 'x', '\u{d7}', '\u{f7}']) {
            let r = self.sign()?.0;
            v = if matches!(op, '/' | '\u{f7}') { v / r } else { v * r };
            percent = false;
        }
        Some((v, percent))
    }
    fn sign(&mut self) -> Option<(f64, bool)> {
        match self.eat(&['-', '+']) {
            Some(c) => {
                self.depth += 1;
                let r = if self.depth > 60 { None } else { self.sign() };
                self.depth -= 1;
                r.map(|(v, p)| (if c == '-' { -v } else { v }, p))
            }
            None => self.power(),
        }
    }
    fn power(&mut self) -> Option<(f64, bool)> {
        let mut v = self.number()?;
        let percent = self.eat(&['%']).is_some();
        if percent {
            v /= 100.0;
        }
        if self.eat(&['^']).is_some() {
            self.depth += 1;
            let r = if self.depth > 60 { None } else { self.sign() };
            self.depth -= 1;
            return Some((v.powf(r?.0), false));
        }
        Some((v, percent))
    }
    fn number(&mut self) -> Option<f64> {
        if self.eat(&['(']).is_some() {
            self.depth += 1;
            let v = if self.depth > 60 { None } else { self.add() }?;
            self.depth -= 1;
            return self.eat(&[')']).map(|_| v);
        }
        let from = self.at;
        while self.s.get(self.at).is_some_and(|c| c.is_ascii_digit() || matches!(c, '.' | ',')) {
            self.at += 1;
        }
        self.s[from..self.at].iter().collect::<String>().replace(',', ".").parse().ok()
    }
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
    fn sums() {
        let c = |t: &str| calculate(t);
        let is = |t, v: &str| assert_eq!(calculate(t).as_deref(), Some(v), "{t}");
        is("2+3*4", "14");
        is("(2+3)*4", "20");
        is("12,5*4", "50");
        is("10/4", "2.5");
        is("1,1+2,2", "3,3");
        is("0.1+0.2", "0.3");
        is("200+18%", "236");
        is("200-10%", "180");
        is("200*10%", "20");
        is("2^3^2", "512");
        is("-2^2", "-4");
        is("-3+5", "2");
        is("5 - -2", "7");
        for no in ["12", "-12", "report-2024", "1/0", "2+", "(2+3", "1.2.3+1", "a+b", "", "2024-", "C:/x"] {
            assert_eq!(c(no), None, "{no}");
        }
        assert_eq!(c(&"(".repeat(5000)), None);
        assert_eq!(c(&format!("1{}1", "-".repeat(5000))), None);
    }

    #[test]
    fn settings_survive_a_round_trip() {
        let pin = App {
            name: "Not Defteri".into(), folded: fold("Not Defteri"), target: "shell:AppsFolder\\x".into(),
            shortcut: None, program: Some(("C:\\n.exe".into(), String::new())),
        };
        let s = Settings { light: true, accent: 0x0078D4, win_key: false, pins: vec![pin.clone(), App { program: None, ..pin }], ..Default::default() };
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse("junk\naccent=zzz\npin=broken\n=\nfuture=1"), Settings::default());
    }

    #[test]
    fn tray_requests() {
        let mut b = vec![0u8; 964];
        let mut put = |at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(0, 0x3475_3423);
        put(4, 1);
        put(8, 956);
        put(12, 0x1234);
        put(16, 7);
        put(20, 1 | 2 | 4 | 8);
        put(24, 0x8001);
        put(28, 0x55);
        put(288, 1);
        put(292, 1);
        put(32, 'S' as u32 | ('e' as u32) << 16);
        let r = parse_tray(&b).unwrap();
        assert_eq!((r.action, r.window, r.id, r.callback, r.icon), (1, 0x1234, 7, Some(0x8001), Some(0x55)));
        assert_eq!((r.tip.as_deref(), r.hidden, r.guid, r.balloon), (Some("Se"), Some(true), None, None));
        assert!(parse_tray(&b[..40]).is_some());
        assert!(parse_tray(&b[..10]).is_none());
        assert!(parse_tray(&[0; 964]).is_none());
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
            name: n.into(), path: n.into(), is_dir: d, hidden: false, size, modified: 0, kind: String::new(), copy: None,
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

    #[test]
    fn text_or_not() {
        assert_eq!(text_of("merhaba dünya".as_bytes()).as_deref(), Some("merhaba dünya"));
        assert_eq!(text_of(b"\xFF\xFEa\0b\0").as_deref(), Some("ab"));
        assert_eq!(text_of(b"\xEF\xBB\xBFx").as_deref(), Some("x"));
        assert_eq!(text_of(&"aş".as_bytes()[..2]).as_deref(), Some("a"));
        assert_eq!(text_of(b"\xDDyi g\xFCn").as_deref(), Some("İyi gün"));
        assert_eq!(text_of(b"MZ\0\x01"), None);
        assert_eq!(text_of(b"%PDF-1.7"), None);
        assert_eq!(text_of(b""), None);
    }
}
