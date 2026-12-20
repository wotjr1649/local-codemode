//! 4바이트 big-endian 길이 + UTF-8 JSON 프레임과 엄격 JSON 파서/직렬화.

use std::collections::HashSet;
use std::fmt;
use std::io::{self, Read, Write};

use crate::ErrorCode;
use crate::limits::MAX_DEPTH;
use crate::message::{Limit, LimitKind};

/// 파싱한 JSON 값. 객체는 원래 순서를 유지하고, 숫자는 정밀도를 잃지 않도록 검증한 원문을 보존한다.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    /// 컨테이너 중첩이 max 이하인지 반복문으로 잰다. Host가 만든 값을 재귀 clone/직렬화하기 전에 거른다.
    pub fn depth_within(&self, max: usize) -> bool {
        let mut stack = vec![(self, 1)];
        while let Some((value, depth)) = stack.pop() {
            let children: Box<dyn Iterator<Item = &Json>> = match value {
                Json::Array(items) => Box::new(items.iter()),
                Json::Object(pairs) => Box::new(pairs.iter().map(|(_, v)| v)),
                _ => continue,
            };
            if depth > max {
                return false;
            }
            stack.extend(children.map(|child| (child, depth + 1)));
        }
        true
    }
}

impl Drop for Json {
    /// 깊게 중첩된 값도 호출 스택을 쓰지 않도록 자식을 꺼내 반복문으로 해제한다.
    fn drop(&mut self) {
        fn take_children(value: &mut Json, stack: &mut Vec<Json>) {
            match value {
                Json::Array(items) => stack.append(items),
                Json::Object(pairs) => stack.extend(pairs.drain(..).map(|(_, v)| v)),
                _ => {}
            }
        }
        let mut stack = Vec::new();
        take_children(self, &mut stack);
        while let Some(mut value) = stack.pop() {
            take_children(&mut value, &mut stack);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireError {
    FrameTooLarge,
    BudgetExceeded,
    Limit(&'static str),
    Truncated,
    InvalidUtf8,
    Syntax,
    DepthExceeded,
    DuplicateKey,
    Schema(&'static str),
    Order(&'static str),
    Io(io::ErrorKind),
}

impl WireError {
    /// 크기·누계·개수 상한은 ResourceLimitExceeded, 나머지 위반은 VerificationFailed(spec §7).
    pub fn code(self) -> ErrorCode {
        match self {
            Self::FrameTooLarge | Self::BudgetExceeded | Self::Limit(_) => {
                ErrorCode::ResourceLimitExceeded
            }
            _ => ErrorCode::VerificationFailed,
        }
    }
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge => f.write_str("frame too large"),
            Self::BudgetExceeded => f.write_str("cumulative byte budget exceeded"),
            Self::Limit(what) => write!(f, "limit exceeded: {what}"),
            Self::Truncated => f.write_str("truncated frame"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8"),
            Self::Syntax => f.write_str("invalid JSON"),
            Self::DepthExceeded => f.write_str("JSON depth exceeded"),
            Self::DuplicateKey => f.write_str("duplicate JSON key"),
            Self::Schema(what) => write!(f, "invalid {what}"),
            Self::Order(what) => write!(f, "order violation: {what}"),
            Self::Io(kind) => write!(f, "I/O error: {kind:?}"),
        }
    }
}

/// 프레임 읽기. 길이와 누계를 확인한 뒤에만 본문 버퍼를 할당한다.
pub struct FrameReader<R> {
    inner: R,
    max_frame: u32,
    remaining: u64,
    failed: Option<WireError>,
    /// Bytes actually read from `inner`; a refused body is never read.
    read: u64,
    /// Declared length of the frame refused by its header.
    refused: Option<u32>,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R, max_frame: u32, max_total: u64) -> Self {
        Self {
            inner,
            max_frame,
            remaining: max_total,
            failed: None,
            read: 0,
            refused: None,
        }
    }

    pub fn bytes_read(&self) -> u64 {
        self.read
    }

    /// Sets the cap of the frames read from now on: a relay reads its `run` frame under a larger one.
    pub fn set_max_frame(&mut self, max_frame: u32) {
        self.max_frame = max_frame;
    }

    /// The R4 limit detail of a header refusal, named for the Worker output channel this reader guards: the declared
    /// frame length, or the declared budget charge (bytes read so far plus the refused body length).
    pub fn limit(&self) -> Option<Limit> {
        let len = u64::from(self.refused?);
        let (kind, observed) = match self.failed? {
            WireError::FrameTooLarge => (LimitKind::WorkerFrameBytes, len),
            WireError::BudgetExceeded => (LimitKind::WorkerStdoutDeclaredBytes, self.read + len),
            _ => return None,
        };
        Some(Limit { kind, observed })
    }

    /// 프레임 경계의 EOF는 `Ok(None)`, 잘린 헤더/본문은 `Truncated`.
    /// 한 번 실패하면 같은 오류를 계속 돌려준다. 실패 지점 이후 바이트를 헤더로 해석하지 않는다.
    pub fn read_frame(&mut self) -> Result<Option<Vec<u8>>, WireError> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        let result = self.read_next();
        if let Err(e) = result {
            self.failed = Some(e);
        }
        result
    }

    fn read_next(&mut self) -> Result<Option<Vec<u8>>, WireError> {
        let mut header = [0u8; 4];
        let mut got = 0;
        while got < header.len() {
            match self.inner.read(&mut header[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => return Err(WireError::Truncated),
                Ok(n) => {
                    got += n;
                    self.read += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(WireError::Io(e.kind())),
            }
        }
        let len = u32::from_be_bytes(header);
        if len > self.max_frame {
            self.refused = Some(len);
            return Err(WireError::FrameTooLarge);
        }
        let cost = 4 + u64::from(len);
        if cost > self.remaining {
            self.refused = Some(len);
            return Err(WireError::BudgetExceeded);
        }
        self.remaining -= cost;
        let mut body = vec![0; len as usize];
        let mut got = 0;
        while got < body.len() {
            match self.inner.read(&mut body[got..]) {
                Ok(0) => return Err(WireError::Truncated),
                Ok(n) => {
                    got += n;
                    self.read += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Err(WireError::Truncated);
                }
                Err(e) => return Err(WireError::Io(e.kind())),
            }
        }
        Ok(Some(body))
    }
}

pub fn write_frame<W: Write>(out: &mut W, body: &[u8], max_frame: u32) -> Result<(), WireError> {
    let len = u32::try_from(body.len())
        .ok()
        .filter(|len| *len <= max_frame)
        .ok_or(WireError::FrameTooLarge)?;
    out.write_all(&len.to_be_bytes())
        .and_then(|()| out.write_all(body))
        .map_err(|e| WireError::Io(e.kind()))
}

/// 엄격 JSON(RFC 8259) 파싱: 중복 key, 깊이 32 초과, 후행 데이터, 잘못된 escape/숫자를 거부한다.
pub fn parse(bytes: &[u8]) -> Result<Json, WireError> {
    let text = std::str::from_utf8(bytes).map_err(|_| WireError::InvalidUtf8)?;
    let mut parser = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    parser.ws();
    let value = parser.value(0)?;
    parser.ws();
    if parser.i != parser.s.len() {
        return Err(WireError::Syntax);
    }
    Ok(value)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, literal: &[u8]) -> Result<(), WireError> {
        if self.s[self.i..].starts_with(literal) {
            self.i += literal.len();
            Ok(())
        } else {
            Err(WireError::Syntax)
        }
    }

    // depth는 현재 값을 감싼 배열/객체 수다. 32겹까지 허용한다.
    fn value(&mut self, depth: usize) -> Result<Json, WireError> {
        match self.peek().ok_or(WireError::Syntax)? {
            b'{' | b'[' if depth >= MAX_DEPTH => Err(WireError::DepthExceeded),
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(Json::String),
            b't' => self.eat(b"true").map(|()| Json::Bool(true)),
            b'f' => self.eat(b"false").map(|()| Json::Bool(false)),
            b'n' => self.eat(b"null").map(|()| Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(WireError::Syntax),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, WireError> {
        self.i += 1;
        let mut pairs = Vec::new();
        let mut seen = HashSet::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Json::Object(pairs));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return Err(WireError::Syntax);
            }
            let key = self.string()?;
            if !seen.insert(key.clone()) {
                return Err(WireError::DuplicateKey);
            }
            self.ws();
            self.eat(b":")?;
            self.ws();
            let value = self.value(depth)?;
            pairs.push((key, value));
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    // 작은 컨테이너가 많은 입력의 힙 증폭을 줄이도록 남는 용량을 돌려준다.
                    pairs.shrink_to_fit();
                    return Ok(Json::Object(pairs));
                }
                _ => return Err(WireError::Syntax),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, WireError> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Json::Array(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth)?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    items.shrink_to_fit();
                    return Ok(Json::Array(items));
                }
                _ => return Err(WireError::Syntax),
            }
        }
    }

    fn string(&mut self) -> Result<String, WireError> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let start = self.i;
            while let Some(c) = self.peek() {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            // 입력 전체가 UTF-8이고 ASCII 경계에서만 멈추므로 이 구간도 UTF-8이다.
            out.push_str(
                std::str::from_utf8(&self.s[start..self.i]).map_err(|_| WireError::Syntax)?,
            );
            match self.peek().ok_or(WireError::Syntax)? {
                b'"' => {
                    self.i += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.i += 1;
                    let escape = self.peek().ok_or(WireError::Syntax)?;
                    self.i += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => out.push(self.unicode_escape()?),
                        _ => return Err(WireError::Syntax),
                    }
                }
                _ => return Err(WireError::Syntax),
            }
        }
    }

    fn unicode_escape(&mut self) -> Result<char, WireError> {
        let high = self.hex4()?;
        let code = if (0xD800..0xDC00).contains(&high) {
            self.eat(b"\\u")?;
            let low = self.hex4()?;
            if !(0xDC00..0xE000).contains(&low) {
                return Err(WireError::Syntax);
            }
            0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
        } else {
            high
        };
        // 짝 없는 low surrogate는 char가 아니므로 거부된다.
        char::from_u32(code).ok_or(WireError::Syntax)
    }

    fn hex4(&mut self) -> Result<u32, WireError> {
        let digits = self.s.get(self.i..self.i + 4).ok_or(WireError::Syntax)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return Err(WireError::Syntax);
        }
        self.i += 4;
        Ok(digits.iter().fold(0, |acc, d| {
            acc * 16 + (*d as char).to_digit(16).unwrap_or(0)
        }))
    }

    fn number(&mut self) -> Result<Json, WireError> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(WireError::Syntax),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return Err(WireError::Syntax);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return Err(WireError::Syntax);
            }
        }
        let literal = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| WireError::Syntax)?;
        Ok(Json::Number(literal.to_owned()))
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        self.i - start
    }
}

impl Json {
    /// 파서와 같은 깊이 한도를 적용해 직렬화한다. 깊은 값을 만들어도 재귀가 한도를 넘지 않는다.
    pub fn to_bytes(&self) -> Result<Vec<u8>, WireError> {
        let mut out = String::new();
        self.write(&mut out, 0)?;
        Ok(out.into_bytes())
    }

    fn write(&self, out: &mut String, depth: usize) -> Result<(), WireError> {
        if matches!(self, Self::Array(_) | Self::Object(_)) && depth >= MAX_DEPTH {
            return Err(WireError::DepthExceeded);
        }
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(literal) => out.push_str(literal),
            Self::String(text) => write_string(text, out),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out, depth + 1)?;
                }
                out.push(']');
            }
            Self::Object(pairs) => {
                out.push('{');
                for (i, (key, value)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(key, out);
                    out.push(':');
                    value.write(out, depth + 1)?;
                }
                out.push('}');
            }
        }
        Ok(())
    }
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => {
                let code = u32::from(c);
                out.push_str("\\u00");
                out.push(char::from_digit(code >> 4, 16).unwrap_or('0'));
                out.push(char::from_digit(code & 0xF, 16).unwrap_or('0'));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    /// m2-run-code spec R4: a valid header whose declared cost exceeds the remaining budget is refused before any body
    /// byte is read (none is supplied); the detail is the declared charge, kept apart from the bytes read.
    #[test]
    fn declared_cost_refusal_reads_no_body() {
        let mut wire = Vec::new();
        write_frame(&mut wire, b"[1]", 1024).unwrap();
        wire.extend(100u32.to_be_bytes());
        let mut r = FrameReader::new(io::Cursor::new(wire), 1024, 10);
        assert_eq!(r.read_frame(), Ok(Some(b"[1]".to_vec())));
        assert_eq!(r.limit(), None);
        assert_eq!(r.read_frame(), Err(WireError::BudgetExceeded));
        assert_eq!(r.bytes_read(), 7 + 4);
        assert_eq!(
            r.limit(),
            Some(Limit {
                kind: LimitKind::WorkerStdoutDeclaredBytes,
                observed: 7 + 4 + 100,
            })
        );
        // A header over the frame cap reports its declared length, not received bytes.
        let mut r = FrameReader::new(io::Cursor::new(2000u32.to_be_bytes()), 1024, u64::MAX);
        assert_eq!(r.read_frame(), Err(WireError::FrameTooLarge));
        assert_eq!(
            r.limit(),
            Some(Limit {
                kind: LimitKind::WorkerFrameBytes,
                observed: 2000,
            })
        );
    }

    /// Review F2: body bytes consumed before EOF or an I/O error count as read; the failure stays sticky.
    #[test]
    fn partial_body_reads_are_counted() {
        let mut wire = 100u32.to_be_bytes().to_vec();
        wire.extend(b"abc");
        let mut r = FrameReader::new(io::Cursor::new(wire.clone()), 1024, u64::MAX);
        assert_eq!(r.read_frame(), Err(WireError::Truncated));
        assert_eq!(r.bytes_read(), 4 + 3);
        assert_eq!(r.read_frame(), Err(WireError::Truncated));

        struct Fails;
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::TimedOut.into())
            }
        }
        let mut r = FrameReader::new(io::Cursor::new(wire).chain(Fails), 1024, u64::MAX);
        assert_eq!(r.read_frame(), Err(WireError::Io(io::ErrorKind::TimedOut)));
        assert_eq!(r.bytes_read(), 4 + 3);
        assert_eq!(r.limit(), None);
    }
}
