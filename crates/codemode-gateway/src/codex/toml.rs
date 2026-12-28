//! The settings of a TOML file by their paths, as far as setup has to tell the two it asks for from all others. The text
//! is read and never changed.

/// One setting: its line, its path, its value as written, without a comment after it, and what a string says.
#[derive(Debug, PartialEq, Eq)]
pub struct Setting {
    pub line: usize,
    pub path: Vec<String>,
    pub value: String,
    pub text: Option<String>,
}

/// Every setting outside arrays; None when the text is not TOML.
pub fn settings(text: &str) -> Option<Vec<Setting>> {
    let mut scan = Scan {
        text,
        at: 0,
        found: Vec::new(),
    };
    let mut table = Vec::new();
    loop {
        scan.blank(true);
        if scan.at == text.len() {
            return Some(scan.found);
        }
        if scan.take("[") {
            let many = scan.take("[");
            table = scan.key()?;
            if !scan.take(if many { "]]" } else { "]" }) {
                return None;
            }
            if many {
                // No setting of one entry among several has a path of its own.
                table.push(String::new());
            }
        } else {
            scan.pair(&table, true)?;
        }
        scan.blank(false);
        if !scan.rest().is_empty() && !scan.rest().starts_with(['\r', '\n']) {
            return None;
        }
    }
}

struct Scan<'a> {
    text: &'a str,
    at: usize,
    found: Vec<Setting>,
}

impl<'a> Scan<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn take(&mut self, what: &str) -> bool {
        let is_next = self.rest().starts_with(what);
        if is_next {
            self.at += what.len();
        }
        is_next
    }

    /// Everything up to the first character for which `stop` holds.
    fn until(&mut self, stop: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest();
        let taken = &rest[..rest.find(stop).unwrap_or(rest.len())];
        self.at += taken.len();
        taken
    }

    /// Skips spaces and a comment, and with `lines` also line ends.
    fn blank(&mut self, lines: bool) {
        loop {
            self.until(|c| !(c == ' ' || c == '\t' || lines && (c == '\r' || c == '\n')));
            if !self.rest().starts_with('#') {
                return;
            }
            self.until(|c| c == '\n');
            if !lines {
                return;
            }
        }
    }

    fn key(&mut self) -> Option<Vec<String>> {
        let mut path = Vec::new();
        loop {
            self.blank(false);
            path.push(if self.rest().starts_with(['"', '\'']) {
                self.string()?
            } else {
                let is_bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
                let bare = self.until(|c| !is_bare(c));
                if bare.is_empty() {
                    return None;
                }
                bare.to_owned()
            });
            self.blank(false);
            if !self.take(".") {
                return Some(path);
            }
        }
    }

    /// What a string says.
    fn string(&mut self) -> Option<String> {
        let quote = self.rest().chars().next()?;
        let long = String::from(quote).repeat(3);
        let end = if self.take(&long) {
            &long[..]
        } else {
            self.at += 1;
            &long[..1]
        };
        // A line end right after the opening is not part of a long string.
        if end.len() == 3 && !self.take("\r\n") {
            self.take("\n");
        }
        let inside = self.at;
        loop {
            if self.take(end) {
                // Up to two more quotes belong to the content of a long string.
                while end.len() == 3 && self.rest().starts_with(quote) {
                    self.at += 1;
                }
                let content = &self.text[inside..self.at - end.len()];
                return if quote == '"' {
                    unescape(content)
                } else {
                    Some(content.to_owned())
                };
            }
            let next = self.rest().chars().next()?;
            if next == '\n' && end.len() == 1 {
                return None;
            }
            self.at += next.len_utf8();
            if next == '\\' && quote == '"' {
                self.at += self.rest().chars().next()?.len_utf8();
            }
        }
    }

    /// One `key = value` under `table`. `kept` is false inside an array.
    fn pair(&mut self, table: &[String], kept: bool) -> Option<()> {
        let line = self.text[..self.at].matches('\n').count() + 1;
        let path = [table, &self.key()?].concat();
        if !self.take("=") {
            return None;
        }
        self.blank(false);
        let from = self.at;
        let text = if self.rest().starts_with(['"', '\'']) {
            Some(self.string()?)
        } else {
            self.value(&path, kept)?;
            None
        };
        if kept {
            let value = self.text[from..self.at].trim_end().to_owned();
            self.found.push(Setting {
                line,
                path,
                value,
                text,
            });
        }
        Some(())
    }

    fn value(&mut self, path: &[String], kept: bool) -> Option<()> {
        if self.rest().starts_with(['"', '\'']) {
            return self.string().map(drop);
        }
        let end = if self.take("[") {
            "]"
        } else if self.take("{") {
            "}"
        } else {
            let plain = self.until(|c| matches!(c, ',' | ']' | '}' | '#' | '\r' | '\n'));
            return (!plain.trim().is_empty()).then_some(());
        };
        loop {
            self.blank(true);
            if self.take(end) {
                return Some(());
            }
            if end == "}" {
                self.pair(path, kept)?;
            } else {
                self.value(path, false)?;
            }
            self.blank(true);
            if !self.take(",") && !self.rest().starts_with(end) {
                return None;
            }
        }
    }
}

/// What the content of a basic string says; None when it has an escape that TOML does not know.
fn unescape(content: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = content;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let kind = rest[at + 1..].chars().next()?;
        rest = &rest[at + 1 + kind.len_utf8()..];
        match kind {
            'b' => out.push('\u{8}'),
            't' => out.push('\t'),
            'n' => out.push('\n'),
            'f' => out.push('\u{c}'),
            'r' => out.push('\r'),
            'e' => out.push('\u{1b}'),
            '"' | '\\' => out.push(kind),
            // A long string leaves out a line end behind this, and all blanks up to the next word.
            ' ' | '\t' | '\r' | '\n' => rest = rest.trim_start(),
            'x' | 'u' | 'U' => {
                let digits = [('x', 2), ('u', 4), ('U', 8)];
                let (_, digits) = digits.into_iter().find(|(of, _)| *of == kind)?;
                let code = u32::from_str_radix(rest.get(..digits)?, 16).ok()?;
                out.push(char::from_u32(code)?);
                rest = &rest[digits..];
            }
            _ => return None,
        }
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_is_found_by_its_path_and_nothing_else_is_taken_for_it() {
        let text = r##"
model_catalog_json = 'a#b' # private note
"quoted key" . x = "\u0041 \" # no"
long = """
daemon_auto_start = true
"""
[features] # comment
daemon_auto_start=true
other = { inner.a = 1, b = ["x, }", { c = 2 }], } # tail
[[many]]
model_catalog_json = "each"
[a."b.c"]
when = 1979-05-27 07:32:00
"##;
        let all = settings(text).unwrap();
        let found: Vec<_> = all
            .iter()
            .map(|s| (s.line, s.path.join("/"), &*s.value))
            .collect();
        let expected = [
            (2, "model_catalog_json", "'a#b'"),
            (3, "quoted key/x", r##""\u0041 \" # no""##),
            (4, "long", "\"\"\"\ndaemon_auto_start = true\n\"\"\""),
            (8, "features/daemon_auto_start", "true"),
            (9, "features/other/inner/a", "1"),
            (9, "features/other/b", r#"["x, }", { c = 2 }]"#),
            (
                9,
                "features/other",
                r#"{ inner.a = 1, b = ["x, }", { c = 2 }], }"#,
            ),
            (11, "many//model_catalog_json", "\"each\""),
            (13, "a/b.c/when", "1979-05-27 07:32:00"),
        ];
        assert_eq!(found, expected.map(|(l, p, v)| (l, p.to_owned(), v)));
        assert_eq!(settings("a = 1\r\nb = '''x''''\r\n").unwrap().len(), 2);
        let texts = [
            (r#""C:\\a\u002Eb\U0000002ec\x2e""#, Some("C:\\a.b.c.")),
            (r"'C:\a.b'", Some(r"C:\a.b")),
            ("\"\"\"a\\\n   b\"\"\"", Some("ab")),
            ("'''\r\na'''", Some("a")),
            ("\"\"\"\n\nb\"\"\"", Some("\nb")),
            ("true", None),
        ];
        for (value, text) in texts {
            let one = settings(&format!(r#""k\U00000065y" = {value}"#)).unwrap();
            assert_eq!((&*one[0].path[0], one[0].text.as_deref()), ("key", text));
        }
        assert_eq!(settings("").unwrap(), []);
    }

    #[test]
    fn a_text_that_is_not_toml_is_refused() {
        for bad in [
            "a",
            "a =",
            "= 1",
            "a = 1 b = 2 ]",
            "[a",
            "[[a]",
            "a = 'x",
            "a = \"\"\"x\"\"",
            "a = [1",
            "a = {b = 1",
            "a = {b}",
            "a = \"x\ny\"",
            "a = 'x' y",
            r#"a = "\q""#,
            r#"a = "\u00""#,
        ] {
            assert!(settings(bad).is_none(), "{bad}");
        }
    }
}
