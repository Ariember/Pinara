use std::fmt;

const MAX_RECORD_BYTES: usize = 1024 * 1024;
const MAX_NESTING: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub struct MiField {
    pub name: String,
    pub value: MiValue,
}

/// Field order and repeated keys matter, e.g. stack=[frame={...},frame={...}].
#[derive(Debug, PartialEq, Eq)]
pub enum MiValue {
    /// Decoded bytes in GDB's output encoding, including escaped non-UTF-8 bytes.
    Const(Vec<u8>),
    Tuple(Vec<MiField>),
    List(Vec<MiValue>),
    ResultList(Vec<MiField>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct MiResult {
    pub class: String,
    pub fields: Vec<MiField>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AsyncKind {
    Exec,
    Status,
    Notify,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StreamKind {
    Console,
    Target,
    Log,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MiRecord {
    Result {
        token: Option<String>,
        result: MiResult,
    },
    Async {
        token: Option<String>,
        kind: AsyncKind,
        data: MiResult,
    },
    Stream {
        kind: StreamKind,
        text: Vec<u8>,
    },
    Prompt,
}

#[derive(Debug, PartialEq, Eq)]
pub struct MiParseError {
    pub offset: usize,
    pub reason: &'static str,
}

impl fmt::Display for MiParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MI record at byte {}: {}", self.offset, self.reason)
    }
}
impl std::error::Error for MiParseError {}

/// One stdout pipe per decoder. Deliver every record in order, even if a later line fails.
#[derive(Default)]
pub struct MiDecoder {
    line: Vec<u8>,
    discarding: bool,
}

impl MiDecoder {
    pub fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(Result<MiRecord, MiParseError>)) {
        for &byte in bytes {
            match byte {
                b'\r' | b'\n' => {
                    if !self.discarding && !self.line.is_empty() {
                        emit(parse_record(&self.line));
                    }
                    self.line.clear();
                    self.discarding = false;
                }
                _ if self.discarding => {}
                _ if self.line.len() == MAX_RECORD_BYTES => {
                    self.discarding = true;
                    emit(Err(MiParseError {
                        offset: MAX_RECORD_BYTES,
                        reason: "record too long",
                    }));
                }
                _ => self.line.push(byte),
            }
        }
    }

    pub fn finish(self) -> Result<(), MiParseError> {
        if self.line.is_empty() || self.discarding {
            return Ok(());
        }
        Err(MiParseError {
            offset: self.line.len(),
            reason: "EOF before record terminator",
        })
    }
}

/// Parse one MI output line without its transport terminator.
pub fn parse_record(line: &[u8]) -> Result<MiRecord, MiParseError> {
    if line.len() > MAX_RECORD_BYTES {
        return Err(MiParseError {
            offset: MAX_RECORD_BYTES,
            reason: "record too long",
        });
    }
    if let Some(offset) = line.iter().position(|b| matches!(b, b'\r' | b'\n')) {
        return Err(MiParseError {
            offset,
            reason: "unexpected record terminator",
        });
    }
    let mut p = Parser { line, pos: 0 };
    if line.trim_ascii_end() == b"(gdb)" {
        return Ok(MiRecord::Prompt);
    }
    let digits = p.take_while(|c| c.is_ascii_digit());
    let token = (!digits.is_empty()).then(|| ascii(digits));
    let prefix = p.byte()?;
    let record = match prefix {
        b'^' => MiRecord::Result {
            token,
            result: p.result(false)?,
        },
        b'*' | b'+' | b'=' => {
            let kind = match prefix {
                b'*' => AsyncKind::Exec,
                b'+' => AsyncKind::Status,
                _ => AsyncKind::Notify,
            };
            MiRecord::Async {
                token,
                kind,
                data: p.result(prefix == b'+')?,
            }
        }
        b'~' | b'@' | b'&' if token.is_none() => {
            let kind = match prefix {
                b'~' => StreamKind::Console,
                b'@' => StreamKind::Target,
                _ => StreamKind::Log,
            };
            let text = if p.peek() == Some(b'"') {
                p.string()?
            } else {
                let mut raw = line[p.pos..].to_vec();
                raw.push(b'\n');
                p.pos = line.len();
                raw
            };
            MiRecord::Stream { kind, text }
        }
        _ => return Err(p.error("invalid record prefix")),
    };
    if p.peek().is_some() {
        return Err(p.error("trailing input"));
    }
    Ok(record)
}

struct Parser<'a> {
    line: &'a [u8],
    pos: usize,
}

fn ascii(bytes: &[u8]) -> String {
    std::str::from_utf8(bytes).expect("ASCII token").to_owned()
}

impl<'a> Parser<'a> {
    fn error(&self, reason: &'static str) -> MiParseError {
        MiParseError {
            offset: self.pos,
            reason,
        }
    }
    fn peek(&self) -> Option<u8> {
        self.line.get(self.pos).copied()
    }
    fn byte(&mut self) -> Result<u8, MiParseError> {
        let b = self
            .peek()
            .ok_or_else(|| self.error("unexpected end of record"))?;
        self.pos += 1;
        Ok(b)
    }
    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() != Some(byte) {
            return false;
        }
        self.pos += 1;
        true
    }
    fn take_while(&mut self, test: impl Fn(u8) -> bool) -> &'a [u8] {
        let start = self.pos;
        while self.peek().is_some_and(&test) {
            self.pos += 1;
        }
        &self.line[start..self.pos]
    }
    fn name(&mut self) -> Result<String, MiParseError> {
        let name =
            self.take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'));
        if name.is_empty() {
            return Err(self.error("expected name"));
        }
        Ok(ascii(name))
    }
    fn result(&mut self, status: bool) -> Result<MiResult, MiParseError> {
        let class = self.name()?;
        // Arm GDB emits +download,{section=...,section-size=...} as an unnamed tuple.
        if status && class == "download" && self.line[self.pos..].starts_with(b",{") {
            self.pos += 2;
            let fields = self.sequence(b'}', |p| p.field(1))?;
            return Ok(MiResult { class, fields });
        }
        let mut fields = Vec::new();
        while self.eat(b',') {
            fields.push(self.field(0)?);
        }
        Ok(MiResult { class, fields })
    }
    fn field(&mut self, depth: usize) -> Result<MiField, MiParseError> {
        let name = self.name()?;
        if !self.eat(b'=') {
            return Err(self.error("expected '='"));
        }
        Ok(MiField {
            name,
            value: self.value(depth)?,
        })
    }
    fn sequence<T>(
        &mut self,
        end: u8,
        mut item: impl FnMut(&mut Self) -> Result<T, MiParseError>,
    ) -> Result<Vec<T>, MiParseError> {
        let mut items = Vec::new();
        if !self.eat(end) {
            loop {
                items.push(item(self)?);
                if self.eat(end) {
                    break;
                }
                if !self.eat(b',') {
                    return Err(self.error("expected separator or closing delimiter"));
                }
            }
        }
        Ok(items)
    }
    fn value(&mut self, depth: usize) -> Result<MiValue, MiParseError> {
        if depth >= MAX_NESTING {
            return Err(self.error("value nesting limit exceeded"));
        }
        match self.peek() {
            Some(b'"') => Ok(MiValue::Const(self.string()?)),
            Some(b'{') => {
                self.pos += 1;
                Ok(MiValue::Tuple(self.sequence(b'}', |p| p.field(depth + 1))?))
            }
            Some(b'[') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'"' | b'{' | b'[' | b']')) {
                    Ok(MiValue::List(self.sequence(b']', |p| p.value(depth + 1))?))
                } else {
                    Ok(MiValue::ResultList(
                        self.sequence(b']', |p| p.field(depth + 1))?,
                    ))
                }
            }
            _ => Err(self.error("expected MI value")),
        }
    }
    fn string(&mut self) -> Result<Vec<u8>, MiParseError> {
        self.pos += 1; // opening quote
        let mut bytes = Vec::new();
        loop {
            match self.byte()? {
                b'"' => return Ok(bytes),
                b'\\' => bytes.push(self.escape()?),
                c => bytes.push(c),
            }
        }
    }
    fn escape(&mut self) -> Result<u8, MiParseError> {
        let c = self.byte()?;
        Ok(match c {
            b'\\' | b'"' | b'\'' | b'?' => c,
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            b'e' => 27,
            b'0'..=b'7' => {
                let mut n = u16::from(c - b'0');
                for _ in 0..2 {
                    let Some(d @ b'0'..=b'7') = self.peek() else {
                        break;
                    };
                    self.pos += 1;
                    n = n * 8 + u16::from(d - b'0');
                }
                u8::try_from(n).map_err(|_| self.error("octal escape exceeds byte"))?
            }
            b'x' => {
                let digits = self.take_while(|b| b.is_ascii_hexdigit());
                u8::from_str_radix(std::str::from_utf8(digits).expect("hex digits"), 16)
                    .map_err(|_| self.error("invalid hexadecimal byte escape"))?
            }
            _ => return Err(self.error("unknown string escape")),
        })
    }
}
