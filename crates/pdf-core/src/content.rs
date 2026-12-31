//! Splits a content stream into operators and remembers where each one is, so that
//! single ones can be replaced while every other byte stays as it was.

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Operand {
    Number(f64),
    Name(Vec<u8>),
    Text(Vec<u8>),
    Array(Vec<Operand>),
    /// Keys and the values' bytes as written.
    Dict(Vec<(Vec<u8>, Vec<u8>)>),
    Other,
}

pub(crate) struct Op<'a> {
    pub name: &'a [u8],
    pub args: &'a [Operand],
    /// Bytes from the first operand to the end of the operator.
    pub start: usize,
    pub end: usize,
}

const MAX_DEPTH: usize = 32;
const MAX_OPERANDS: usize = 64;

fn is_space(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_delimiter(b: u8) -> bool {
    b"()<>[]{}/%".contains(&b)
}

struct Lexer<'a> {
    data: &'a [u8],
    at: usize,
}

enum Token<'a> {
    Operand(Operand),
    Word(&'a [u8]),
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.data.get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.at += 1;
                }
            } else if is_space(b) {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn word(&mut self) -> &'a [u8] {
        let start = self.at;
        while self.peek().is_some_and(|b| !is_space(b) && !is_delimiter(b)) {
            self.at += 1;
        }
        &self.data[start..self.at]
    }

    fn name(&mut self) -> Vec<u8> {
        self.at += 1;
        let raw = self.word();
        let hex = |b: Option<&u8>| (*b? as char).to_digit(16);
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            match (raw[i], hex(raw.get(i + 1)), hex(raw.get(i + 2))) {
                (b'#', Some(a), Some(b)) => {
                    out.push((a * 16 + b) as u8);
                    i += 3;
                }
                (c, ..) => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        out
    }

    fn literal(&mut self) -> Vec<u8> {
        self.at += 1;
        let mut out = vec![];
        let mut depth = 1;
        while let Some(b) = self.peek() {
            self.at += 1;
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                b'\\' => {
                    let Some(c) = self.peek() else { break };
                    self.at += 1;
                    match c {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => self.at += usize::from(self.peek() == Some(b'\n')),
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = u32::from(c - b'0');
                            for _ in 0..2 {
                                let Some(d @ b'0'..=b'7') = self.peek() else { break };
                                v = v * 8 + u32::from(d - b'0');
                                self.at += 1;
                            }
                            out.push(v as u8);
                        }
                        c => out.push(c),
                    }
                    continue;
                }
                // Line ends count as one line feed, however they are written.
                b'\r' => {
                    self.at += usize::from(self.peek() == Some(b'\n'));
                    out.push(b'\n');
                    continue;
                }
                _ => {}
            }
            out.push(b);
        }
        out
    }

    fn hex(&mut self) -> Vec<u8> {
        self.at += 1;
        let mut digits = vec![];
        while let Some(b) = self.peek() {
            self.at += 1;
            if b == b'>' {
                break;
            }
            digits.extend((b as char).to_digit(16).map(|d| d as u8));
        }
        digits.chunks(2).map(|c| c[0] << 4 | c.get(1).copied().unwrap_or(0)).collect()
    }

    fn token(&mut self, depth: usize) -> Option<Token<'a>> {
        self.skip_space();
        let operand = match self.peek()? {
            b'/' => Operand::Name(self.name()),
            b'(' => Operand::Text(self.literal()),
            b'<' if self.data.get(self.at + 1) == Some(&b'<') => {
                self.at += 2;
                self.dict(depth)
            }
            b'<' => Operand::Text(self.hex()),
            b'[' => {
                self.at += 1;
                let mut items = vec![];
                loop {
                    self.skip_space();
                    match self.peek() {
                        None => break,
                        Some(b']') => {
                            self.at += 1;
                            break;
                        }
                        _ if depth >= MAX_DEPTH => return None,
                        _ => {
                            if let Token::Operand(o) = self.token(depth + 1)? {
                                items.push(o);
                            }
                        }
                    }
                }
                Operand::Array(items)
            }
            b')' | b'>' | b']' | b'{' | b'}' => {
                self.at += 1;
                Operand::Other
            }
            _ => {
                let word = self.word();
                match std::str::from_utf8(word).ok().and_then(number) {
                    Some(n) => Operand::Number(n),
                    None if matches!(word, b"true" | b"false" | b"null") => Operand::Other,
                    None => return Some(Token::Word(word)),
                }
            }
        };
        Some(Token::Operand(operand))
    }

    fn dict(&mut self, depth: usize) -> Operand {
        let mut out = vec![];
        loop {
            self.skip_space();
            match self.peek() {
                Some(b'/') if depth < MAX_DEPTH => {
                    let key = self.name();
                    self.skip_space();
                    let start = self.at;
                    if self.peek() == Some(b'>') || self.token(depth + 1).is_none() {
                        continue;
                    }
                    out.push((key, self.data[start..self.at].to_vec()));
                }
                Some(b'>') => {
                    self.at = (self.at + 2).min(self.data.len());
                    break;
                }
                None => break,
                _ if depth >= MAX_DEPTH => break,
                _ => _ = self.token(depth + 1),
            }
        }
        Operand::Dict(out)
    }

    /// Skips the data of an inline image up to and including `EI`.
    fn inline_image(&mut self) {
        let mut i = self.at + 1;
        while i + 2 <= self.data.len() {
            let ends = &self.data[i..i + 2] == b"EI"
                && is_space(self.data[i - 1])
                && self.data.get(i + 2).is_none_or(|b| is_space(*b))
                // Picture data may hold these letters by chance; what follows then is not text.
                && self.data[i + 2..].iter().take(12).all(|b| is_space(*b) || (32..127).contains(b));
            if ends {
                self.at = i + 2;
                return;
            }
            i += 1;
        }
        self.at = self.data.len();
    }
}

/// Numbers as lenient as readers take them (`--5`, `1.`, `.5`).
fn number(s: &str) -> Option<f64> {
    let first = s.bytes().next()?;
    if !(first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.')) {
        return None;
    }
    let digits = s.trim_start_matches(['+', '-']);
    let v: f64 = if digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        digits.parse().ok()?
    } else {
        // For example "12-34": what comes before counts.
        let end = digits.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        if digits.as_bytes()[end] != b'-' {
            return None;
        }
        digits[..end].parse().ok()?
    };
    Some(if s.starts_with('-') { -v } else { v })
}

/// Calls `f` for every operator in order.
pub(crate) fn for_each_op(data: &[u8], mut f: impl FnMut(Op)) {
    let mut lex = Lexer { data, at: 0 };
    let mut args: Vec<Operand> = vec![];
    let mut start = None;
    loop {
        lex.skip_space();
        let at = lex.at;
        match lex.token(0) {
            None => break,
            Some(Token::Operand(o)) => {
                start.get_or_insert(at);
                if args.len() < MAX_OPERANDS {
                    args.push(o);
                }
            }
            Some(Token::Word(name)) => {
                if name.is_empty() {
                    lex.at += 1; // not reachable with valid data; never stand still
                    continue;
                }
                if name == b"ID" {
                    lex.inline_image();
                }
                f(Op { name, args: &args, start: start.take().unwrap_or(at), end: lex.at });
                args.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(data: &[u8]) -> Vec<(String, Vec<Operand>, String)> {
        let mut out = vec![];
        for_each_op(data, |o| {
            let raw = String::from_utf8_lossy(&data[o.start..o.end]).into_owned();
            out.push((String::from_utf8_lossy(o.name).into_owned(), o.args.to_vec(), raw));
        });
        out
    }

    #[test]
    fn operators_are_found_with_their_place() {
        let got = ops(b"q % note (\n1 0 0 1 -5 .5 cm\n[(a\\)\\101) -20 <4 1 4>]TJ/F#31 12 Tf Q");
        let names: Vec<_> = got.iter().map(|o| o.0.as_str()).collect();
        assert_eq!(names, ["q", "cm", "TJ", "Tf", "Q"]);
        assert_eq!(got[1].1[4..], [Operand::Number(-5.0), Operand::Number(0.5)]);
        let text = |s: &[u8]| Operand::Text(s.to_vec());
        assert_eq!(got[2].1, [Operand::Array(vec![text(b"a)A"), Operand::Number(-20.0), text(b"A@")])]);
        assert_eq!(got[2].2, "[(a\\)\\101) -20 <4 1 4>]TJ");
        assert_eq!(got[3].1[0], Operand::Name(b"F1".to_vec()));
    }

    #[test]
    fn pictures_inside_the_page_are_skipped() {
        let got = ops(b"BI /W 2 /H 1 ID \x01 EI\x02\x80 (Tj EI Q (x) Tj");
        let names: Vec<_> = got.iter().map(|o| o.0.as_str()).collect();
        assert_eq!(names, ["BI", "ID", "Q", "Tj"]);
    }

    #[test]
    fn dictionaries_keep_their_values_as_written() {
        let got = ops(b"/Span <</MCID 3/ActualText (a>>b) /X [1 <</Y 2>>]>> BDC");
        let Operand::Dict(d) = &got[0].1[1] else { panic!() };
        assert_eq!(d[0], (b"MCID".to_vec(), b"3".to_vec()));
        assert_eq!(d[1].1, b"(a>>b)");
        assert_eq!(d[2].1, b"[1 <</Y 2>>]");
    }

    #[test]
    fn broken_streams_always_end() {
        for s in [&b"[[[[(("[..], b"<<<<<<", b"<< /A", b") ] > }", b"BI ID", b"(a\\", b"<12", b"1 2 3", b"<</A>>", b"\x80\xff q"] {
            ops(s);
        }
        ops(&b"[".repeat(5000));
        ops(&b"<<".repeat(5000));
        ops(&b"<</A ".repeat(5000));
    }
}
