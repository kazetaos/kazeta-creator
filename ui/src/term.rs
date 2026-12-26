//! What a command prints on its terminal, as lines: enough of a terminal for progress bars that
//! redraw their line and for finding the prompt it's waiting at.

const MAX_LINES: usize = 5000;

#[derive(Default)]
pub struct Term {
    lines: Vec<String>,
    /// The line being written, and where on it
    line: Vec<char>,
    col: usize,
    escape: Escape,
    /// Bytes of a character cut off at the end of a read
    partial: Vec<u8>,
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Escape {
    #[default]
    None,
    Start,
    /// ESC [ ... letter
    Csi,
    /// ESC ] ... BEL, or ESC \
    Osc,
    OscEnd,
    /// ESC ( and similar, followed by one character
    Charset,
}

impl Term {
    pub fn write(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        let bytes = std::mem::take(&mut self.partial);
        let mut rest = &bytes[..];
        loop {
            match std::str::from_utf8(rest) {
                Ok(s) => return s.chars().for_each(|c| self.put(c)),
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    std::str::from_utf8(good).unwrap_or_default().chars().for_each(|c| self.put(c));
                    match e.error_len() {
                        Some(n) => {
                            self.put('\u{fffd}');
                            rest = &bad[n..];
                        }
                        None => return self.partial = bad.to_vec(),
                    }
                }
            }
        }
    }

    /// A line of the UI's own
    pub fn say(&mut self, text: &str) {
        if !self.line.is_empty() {
            self.newline();
        }
        text.chars().for_each(|c| self.put(c));
        self.newline();
    }

    fn put(&mut self, c: char) {
        match self.escape {
            Escape::None => {}
            Escape::Start => {
                self.escape = match c {
                    '[' => Escape::Csi,
                    ']' => Escape::Osc,
                    '(' | ')' | '#' => Escape::Charset,
                    _ => Escape::None,
                };
                return;
            }
            Escape::Csi => {
                if ('\x40'..='\x7e').contains(&c) {
                    self.escape = Escape::None;
                    if c == 'K' {
                        self.line.truncate(self.col);
                    }
                }
                return;
            }
            Escape::Osc => {
                match c {
                    '\x07' => self.escape = Escape::None,
                    '\x1b' => self.escape = Escape::OscEnd,
                    _ => {}
                }
                return;
            }
            Escape::OscEnd | Escape::Charset => return self.escape = Escape::None,
        }
        match c {
            '\x1b' => self.escape = Escape::Start,
            '\n' => self.newline(),
            '\r' => self.col = 0,
            '\x08' => self.col = self.col.saturating_sub(1),
            '\t' => (0..8 - self.col % 8).for_each(|_| self.put(' ')),
            c if c.is_control() => {}
            c => {
                if self.col < self.line.len() {
                    self.line[self.col] = c;
                } else {
                    self.line.push(c);
                }
                self.col += 1;
            }
        }
    }

    fn newline(&mut self) {
        if self.lines.len() >= MAX_LINES {
            self.lines.drain(..MAX_LINES / 5);
        }
        self.lines.push(self.line.iter().collect::<String>().trim_end().to_string());
        self.line.clear();
        self.col = 0;
    }

    pub fn current(&self) -> String {
        self.line.iter().collect()
    }

    /// Every line, with the one being written
    pub fn lines(&self) -> Vec<String> {
        let mut out = self.lines.clone();
        if !self.line.is_empty() {
            out.push(self.current());
        }
        out
    }

    #[cfg(test)]
    pub fn contains(&self, text: &str) -> bool {
        self.lines.iter().any(|l| l.contains(text))
    }

    /// The question the command is waiting at, if the line being written looks like one
    pub fn prompt(&self) -> Option<String> {
        let line = self.current();
        let line = line.trim();
        (line.ends_with([':', '?', '>']) && !line.contains("://")).then(|| line.to_string())
    }

    /// The progress shown on the last line (0 to 1): "34.5%", or steamcmd's "progress: 34.56 ("
    pub fn progress(&self) -> Option<f32> {
        let current = self.current();
        let line = if current.trim().is_empty() { self.lines.last()? } else { &current };
        let end = match line.rfind('%') {
            Some(p) => p,
            None => {
                let p = line.rfind("progress: ")? + "progress: ".len();
                p + line[p..].find(' ')?
            }
        };
        let digits = line[..end].trim_end();
        let start = digits.rfind(|c: char| !c.is_ascii_digit() && c != '.').map_or(0, |p| {
            p + digits[p..].chars().next().map_or(1, char::len_utf8)
        });
        digits[start..].parse::<f32>().ok().filter(|p| (0.0..=100.0).contains(p)).map(|p| p / 100.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(s: &str) -> Term {
        let mut t = Term::default();
        t.write(s.as_bytes());
        t
    }

    #[test]
    fn redraws_lines() {
        let t = term("one\r\n\r   5% of 1 GB\r  12% of 1 GB");
        assert_eq!(t.lines(), ["one", "  12% of 1 GB"]);
        assert_eq!(t.progress(), Some(0.12));
        assert_eq!(term("\x1b[1;32mhi\x1b[0m\x1b]0;title\x07!\n").lines(), ["hi!"]);
        assert_eq!(term("long line\r\x1b[Kab").lines(), ["ab"]);
    }

    #[test]
    fn split_characters() {
        let mut t = Term::default();
        let bytes = "é\n".as_bytes();
        t.write(&bytes[..1]);
        t.write(&bytes[1..]);
        t.write(b"\xffx");
        assert_eq!(t.lines(), ["é", "\u{fffd}x"]);
    }

    #[test]
    fn finds_progress() {
        assert_eq!(term(" Update state (0x61) downloading, progress: 34.50 (1 / 2)\r\n").progress(), Some(0.345));
        assert_eq!(term("####   100.0%").progress(), Some(1.0));
        assert_eq!(term("[=====>  ] 7.5%").progress(), Some(0.075));
        assert_eq!(term("é%").progress(), None);
        assert_eq!(term("%").progress(), None);
        assert_eq!(term("done").progress(), None);
    }

    #[test]
    fn finds_prompts() {
        assert_eq!(term("Hi\r\n[sudo] password for me: ").prompt().as_deref(), Some("[sudo] password for me:"));
        assert_eq!(term("https://x.y/?a:").prompt(), None);
        assert_eq!(term("password:\r\n").prompt(), None);
    }
}
