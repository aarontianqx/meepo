//! The frames of the Feishu long connection: protobuf messages `pbbp2.Frame` and
//! `pbbp2.Header`, encoded by hand because they are two small messages.

use thiserror::Error;

/// `method` of a frame that carries connection control (ping, pong).
pub const METHOD_CONTROL: i32 = 0;
/// `method` of a frame that carries an event or a callback.
pub const METHOD_DATA: i32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Header {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Frame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<Header>,
    pub payload_encoding: Option<String>,
    pub payload_type: Option<String>,
    pub payload: Vec<u8>,
    pub log_id_new: Option<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DecodeError {
    #[error("the frame ends inside a field")]
    Truncated,
    #[error("a varint is longer than 10 bytes")]
    Varint,
    #[error("unsupported wire type {0}")]
    WireType(u8),
    #[error("a text field is not UTF-8")]
    Utf8,
}

impl Frame {
    /// The value of the first header named `key`.
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.key == key)
            .map(|header| header.value.as_str())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.payload.len());
        put_varint_field(&mut out, 1, self.seq_id);
        put_varint_field(&mut out, 2, self.log_id);
        put_varint_field(&mut out, 3, i64::from(self.service) as u64);
        put_varint_field(&mut out, 4, i64::from(self.method) as u64);
        for header in &self.headers {
            let mut inner = Vec::new();
            put_bytes_field(&mut inner, 1, header.key.as_bytes());
            put_bytes_field(&mut inner, 2, header.value.as_bytes());
            put_bytes_field(&mut out, 5, &inner);
        }
        if let Some(encoding) = &self.payload_encoding {
            put_bytes_field(&mut out, 6, encoding.as_bytes());
        }
        if let Some(kind) = &self.payload_type {
            put_bytes_field(&mut out, 7, kind.as_bytes());
        }
        if !self.payload.is_empty() {
            put_bytes_field(&mut out, 8, &self.payload);
        }
        if let Some(id) = &self.log_id_new {
            put_bytes_field(&mut out, 9, id.as_bytes());
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Frame, DecodeError> {
        let mut frame = Frame::default();
        let mut reader = Reader { bytes, at: 0 };
        while let Some((field, wire)) = reader.tag()? {
            match (field, wire) {
                (1, 0) => frame.seq_id = reader.varint()?,
                (2, 0) => frame.log_id = reader.varint()?,
                (3, 0) => frame.service = reader.varint()? as i32,
                (4, 0) => frame.method = reader.varint()? as i32,
                (5, 2) => frame.headers.push(decode_header(reader.bytes()?)?),
                (6, 2) => frame.payload_encoding = Some(reader.text()?),
                (7, 2) => frame.payload_type = Some(reader.text()?),
                (8, 2) => frame.payload = reader.bytes()?.to_vec(),
                (9, 2) => frame.log_id_new = Some(reader.text()?),
                (_, wire) => reader.skip(wire)?,
            }
        }
        Ok(frame)
    }
}

fn decode_header(bytes: &[u8]) -> Result<Header, DecodeError> {
    let mut header = Header::default();
    let mut reader = Reader { bytes, at: 0 };
    while let Some((field, wire)) = reader.tag()? {
        match (field, wire) {
            (1, 2) => header.key = reader.text()?,
            (2, 2) => header.value = reader.text()?,
            (_, wire) => reader.skip(wire)?,
        }
    }
    Ok(header)
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    put_varint(out, u64::from(field) << 3);
    put_varint(out, value);
}

fn put_bytes_field(out: &mut Vec<u8>, field: u32, value: &[u8]) {
    put_varint(out, (u64::from(field) << 3) | 2);
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// The next field number and wire type; `None` at the end.
    fn tag(&mut self) -> Result<Option<(u32, u8)>, DecodeError> {
        if self.at >= self.bytes.len() {
            return Ok(None);
        }
        let tag = self.varint()?;
        Ok(Some(((tag >> 3) as u32, (tag & 7) as u8)))
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *self.bytes.get(self.at).ok_or(DecodeError::Truncated)?;
            self.at += 1;
            if shift < 64 {
                value |= u64::from(byte & 0x7f) << shift;
            }
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(DecodeError::Varint)
    }

    fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let length = usize::try_from(self.varint()?).map_err(|_| DecodeError::Truncated)?;
        let end = self.at.checked_add(length).ok_or(DecodeError::Truncated)?;
        let slice = self.bytes.get(self.at..end).ok_or(DecodeError::Truncated)?;
        self.at = end;
        Ok(slice)
    }

    fn text(&mut self) -> Result<String, DecodeError> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| DecodeError::Utf8)
    }

    fn skip(&mut self, wire: u8) -> Result<(), DecodeError> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => self.advance(8)?,
            2 => {
                self.bytes()?;
            }
            5 => self.advance(4)?,
            other => return Err(DecodeError::WireType(other)),
        }
        Ok(())
    }

    fn advance(&mut self, count: usize) -> Result<(), DecodeError> {
        let end = self.at.checked_add(count).ok_or(DecodeError::Truncated)?;
        if end > self.bytes.len() {
            return Err(DecodeError::Truncated);
        }
        self.at = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Frame {
        Frame {
            seq_id: 7,
            log_id: 300,
            service: 12,
            method: METHOD_DATA,
            headers: vec![
                Header {
                    key: "type".into(),
                    value: "event".into(),
                },
                Header {
                    key: "message_id".into(),
                    value: "m1".into(),
                },
            ],
            payload_encoding: None,
            payload_type: None,
            payload: b"{\"a\":1}".to_vec(),
            log_id_new: Some("x".into()),
        }
    }

    #[test]
    fn a_frame_survives_a_round_trip() {
        let frame = sample();
        assert_eq!(Frame::decode(&frame.encode()), Ok(frame));
    }

    #[test]
    fn the_wire_form_matches_the_published_schema() {
        let frame = Frame {
            seq_id: 1,
            method: METHOD_CONTROL,
            headers: vec![Header {
                key: "type".into(),
                value: "ping".into(),
            }],
            ..Frame::default()
        };
        // field 1 = 1, field 2 = 0, field 3 = 0, field 4 = 0, field 5 = {1: "type", 2: "ping"}
        assert_eq!(
            frame.encode(),
            [
                0x08, 1, 0x10, 0, 0x18, 0, 0x20, 0, 0x2a, 12, 0x0a, 4, b't', b'y', b'p', b'e',
                0x12, 4, b'p', b'i', b'n', b'g'
            ]
        );
    }

    #[test]
    fn unknown_fields_are_skipped() {
        let mut bytes = sample().encode();
        // field 15, varint 5
        bytes.extend_from_slice(&[0x78, 5]);
        assert_eq!(Frame::decode(&bytes), Ok(sample()));
    }

    #[test]
    fn a_cut_frame_is_an_error_not_a_panic() {
        let bytes = sample().encode();
        for cut in 1..bytes.len() {
            let _ = Frame::decode(&bytes[..cut]);
        }
        assert_eq!(Frame::decode(&[0x2a, 40, 1]), Err(DecodeError::Truncated));
    }

    #[test]
    fn header_lookup_finds_the_first_match() {
        assert_eq!(sample().header("type"), Some("event"));
        assert_eq!(sample().header("none"), None);
    }
}
