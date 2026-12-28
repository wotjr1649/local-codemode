//! The messages of `codex.code_mode.v1` this server takes and gives, in protobuf wire form. Only the fields it uses are
//! named; others are skipped, as protobuf asks.

/// A message that is not valid protobuf.
#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

#[derive(Debug, PartialEq, Eq)]
pub enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    /// A fixed-size field: none of these messages uses one.
    Other,
}

impl<'a> Field<'a> {
    pub fn text(self) -> Result<String, Malformed> {
        let bytes = self.bytes()?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| Malformed)
    }

    pub fn bytes(self) -> Result<&'a [u8], Malformed> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            _ => Err(Malformed),
        }
    }

    pub fn number(self) -> Result<u64, Malformed> {
        match self {
            Self::Number(number) => Ok(number),
            _ => Err(Malformed),
        }
    }
}

/// The fields of a message, in order.
pub struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Result<u64, Malformed> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let (byte, rest) = self.0.split_first().ok_or(Malformed)?;
            self.0 = rest;
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(Malformed)
    }

    fn take(&mut self, n: u64) -> Result<&'a [u8], Malformed> {
        let n = usize::try_from(n).map_err(|_| Malformed)?;
        let (taken, rest) = self.0.split_at_checked(n).ok_or(Malformed)?;
        self.0 = rest;
        Ok(taken)
    }

    /// The next field and its number; None at the end.
    pub fn field(&mut self) -> Result<Option<(u64, Field<'a>)>, Malformed> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let field = match key & 7 {
            0 => Field::Number(self.varint()?),
            1 => self.take(8).map(|_| Field::Other)?,
            2 => {
                let n = self.varint()?;
                Field::Bytes(self.take(n)?)
            }
            5 => self.take(4).map(|_| Field::Other)?,
            _ => return Err(Malformed),
        };
        Ok(Some((key >> 3, field)))
    }
}

/// A message being written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message(pub Vec<u8>);

impl Message {
    fn varint(&mut self, mut value: u64) {
        while value > 0x7F {
            self.0.push(value as u8 | 0x80);
            value >>= 7;
        }
        self.0.push(value as u8);
    }

    pub fn number(mut self, field: u64, value: u64) -> Self {
        self.varint(field << 3);
        self.varint(value);
        self
    }

    pub fn bytes(mut self, field: u64, value: &[u8]) -> Self {
        self.varint(field << 3 | 2);
        self.varint(value.len() as u64);
        self.0.extend_from_slice(value);
        self
    }

    pub fn text(self, field: u64, value: &str) -> Self {
        self.bytes(field, value.as_bytes())
    }

    pub fn message(self, field: u64, value: &Message) -> Self {
        self.bytes(field, &value.0)
    }
}

/// The text fields `wanted` of a message that holds nothing else of interest; an absent one is empty.
pub fn texts<const N: usize>(message: &[u8], wanted: [u64; N]) -> Result<[String; N], Malformed> {
    let mut out = [const { String::new() }; N];
    let mut fields = Fields(message);
    while let Some((number, field)) = fields.field()? {
        if let Some(at) = wanted.iter().position(|w| *w == number) {
            out[at] = field.text()?;
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    /// The flat name that scripts use.
    pub name: String,
    pub tool: String,
    pub namespace: Option<String>,
    pub description: String,
    pub kind: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Execute {
    pub session: String,
    pub execution: String,
    pub call: String,
    pub source: String,
    pub tools: Vec<Tool>,
    pub yield_ms: Option<u64>,
    /// Set when the client refers to a tool list it sent before, which this server never offers.
    pub revision: bool,
}

impl Execute {
    pub fn read(message: &[u8]) -> Result<Self, Malformed> {
        let mut out = Self::default();
        let mut fields = Fields(message);
        while let Some((number, field)) = fields.field()? {
            match number {
                1 => out.session = field.text()?,
                2 => out.execution = field.text()?,
                3 => out.call = field.text()?,
                4 => out.source = field.text()?,
                5 => out.tools.push(Tool::read(field.bytes()?)?),
                6 => out.yield_ms = Some(field.number()?),
                8 => out.revision = true,
                _ => {}
            }
        }
        Ok(out)
    }
}

impl Tool {
    fn read(message: &[u8]) -> Result<Self, Malformed> {
        let mut out = Self {
            name: String::new(),
            tool: String::new(),
            namespace: None,
            description: String::new(),
            kind: 0,
        };
        let mut fields = Fields(message);
        while let Some((number, field)) = fields.field()? {
            match number {
                1 => out.name = field.text()?,
                2 => {
                    let mut name = Fields(field.bytes()?);
                    while let Some((number, field)) = name.field()? {
                        match number {
                            1 => out.tool = field.text()?,
                            2 => out.namespace = Some(field.text()?),
                            _ => {}
                        }
                    }
                }
                3 => out.description = field.text()?,
                4 => out.kind = field.number()?,
                _ => {}
            }
        }
        // A tool without a name or of a kind this protocol does not have cannot be called back.
        let known = !out.name.is_empty() && !out.tool.is_empty() && matches!(out.kind, 1 | 2);
        known.then_some(out).ok_or(Malformed)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Complete {
    pub session: String,
    pub invocation: String,
    pub answer: Option<Result<String, String>>,
}

impl Complete {
    pub fn read(message: &[u8]) -> Result<Self, Malformed> {
        let mut out = Self::default();
        let mut fields = Fields(message);
        while let Some((number, field)) = fields.field()? {
            match number {
                1 => out.session = field.text()?,
                2 => out.invocation = field.text()?,
                3 => {
                    let [json] = texts(field.bytes()?, [1])?;
                    out.answer = Some(Ok(json));
                }
                4 => {
                    let [why] = texts(field.bytes()?, [1])?;
                    out.answer = Some(Err(why));
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_reads_back_as_written() {
        let message = Message::default()
            .text(1, "λ")
            .number(2, 300)
            .number(3, u64::MAX)
            .message(4, &Message::default().bytes(1, b""));
        assert_eq!(message.0[..4], [0x0A, 2, 0xCE, 0xBB]);
        assert_eq!(message.0[4..7], [0x10, 0xAC, 0x02]);
        let mut fields = Fields(&message.0);
        assert_eq!(fields.field(), Ok(Some((1, Field::Bytes("λ".as_bytes())))));
        assert_eq!(fields.field(), Ok(Some((2, Field::Number(300)))));
        assert_eq!(fields.field(), Ok(Some((3, Field::Number(u64::MAX)))));
        assert_eq!(fields.field(), Ok(Some((4, Field::Bytes(&[0x0A, 0])))));
        assert_eq!(fields.field(), Ok(None));
    }

    #[test]
    fn a_broken_message_is_refused_and_an_unknown_field_is_not() {
        for bad in [
            &[0x0A, 5, b'x'][..],
            &[0x80],
            &[0xFF; 11],
            &[0x0B],
            &[0x0D, 0, 0],
            &[0x0A, 1, 0xFF],
        ] {
            assert!(texts(bad, [1]).is_err(), "{bad:?}");
        }
        let extra = [
            0x79, 0, 0, 0, 0, 0, 0, 0, 0, 0x7D, 0, 0, 0, 0, 0x0A, 1, b'a',
        ];
        assert_eq!(texts(&extra, [1, 2]), Ok(["a".to_owned(), String::new()]));
    }

    #[test]
    fn an_execute_request_keeps_each_tools_two_names() {
        let name = Message::default().text(1, "read.x").text(2, "files");
        let tool = Message::default()
            .text(1, "files__read_x")
            .message(2, &name)
            .text(3, "reads")
            .number(4, 1);
        let execute = |tool: &Message| {
            Message::default()
                .text(1, "s")
                .text(2, "e")
                .text(3, "c")
                .text(4, "text(1)")
                .message(5, tool)
                .number(6, 5)
        };
        let read = Execute::read(&execute(&tool).0).unwrap();
        assert_eq!(
            (&*read.source, read.yield_ms, read.revision),
            ("text(1)", Some(5), false)
        );
        let expected = Tool {
            name: "files__read_x".into(),
            tool: "read.x".into(),
            namespace: Some("files".into()),
            description: "reads".into(),
            kind: 1,
        };
        assert_eq!(read.tools, [expected]);
        assert!(
            Execute::read(&execute(&tool).number(8, 1).0)
                .unwrap()
                .revision
        );
        let odd = Message::default()
            .text(1, "x")
            .message(2, &name)
            .number(4, 7);
        assert_eq!(Execute::read(&execute(&odd).0), Err(Malformed));
    }
}
