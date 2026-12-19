use super::Frame;
use bytes::Bytes;
use thiserror::Error;

pub const MAX_ARRAY_COUNT: usize = 1024;
pub const MAX_BULK_LEN: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 16;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("invalid RESP frame")]
    InvalidFrame,
    #[error("invalid RESP length")]
    InvalidLength,
    #[error("RESP frame exceeds size limit")]
    TooLarge,
    #[error("RESP nesting limit exceeded")]
    TooDeep,
}

pub fn parse_frame(input: &[u8]) -> Result<Option<(Frame, usize)>, ParseError> {
    Ok(parse_at(input, 0, 0)?.map(|(frame, used)| (frame.into_owned(), used)))
}

// Incomplete arrays are parsed again after each TCP read. Borrow completed
// arguments until the entire frame is available so a large key is copied once.
enum Parsed<'a> {
    Simple(&'a [u8]),
    Error(&'a [u8]),
    Integer(i64),
    Bulk(Option<&'a [u8]>),
    Array(Vec<Parsed<'a>>),
    NullArray,
}

impl Parsed<'_> {
    fn into_owned(self) -> Frame {
        match self {
            Self::Simple(s) => Frame::Simple(Bytes::copy_from_slice(s)),
            Self::Error(s) => Frame::Error(String::from_utf8_lossy(s).into_owned()),
            Self::Integer(n) => Frame::Integer(n.into()),
            Self::Bulk(data) => Frame::Bulk(data.map(Bytes::copy_from_slice)),
            Self::Array(items) => Frame::Array(items.into_iter().map(Self::into_owned).collect()),
            Self::NullArray => Frame::NullArray,
        }
    }
}

fn line(input: &[u8], start: usize, max_len: usize) -> Result<Option<(&[u8], usize)>, ParseError> {
    let bytes = &input[start..];
    let len = bytes
        .iter()
        .position(|b| matches!(b, b'\r' | b'\n'))
        .unwrap_or(bytes.len());
    if len > max_len {
        return Err(ParseError::TooLarge);
    }
    match &bytes[len..] {
        [] | [b'\r'] => Ok(None),
        [b'\r', b'\n', ..] => Ok(Some((&bytes[..len], start + len + 2))),
        _ => Err(ParseError::InvalidFrame),
    }
}

fn length(input: &[u8], max: usize) -> Result<Option<usize>, ParseError> {
    if input == b"-1" {
        return Ok(None);
    }
    if input.is_empty() || !input.iter().all(u8::is_ascii_digit) {
        return Err(ParseError::InvalidLength);
    }
    let len = std::str::from_utf8(input)
        .map_err(|_| ParseError::InvalidLength)?
        .parse::<usize>()
        .map_err(|_| ParseError::TooLarge)?;
    if len > max {
        return Err(ParseError::TooLarge);
    }
    Ok(Some(len))
}

fn parse_at(
    input: &[u8],
    start: usize,
    depth: usize,
) -> Result<Option<(Parsed<'_>, usize)>, ParseError> {
    if depth > MAX_DEPTH {
        return Err(ParseError::TooDeep);
    }
    if start >= input.len() {
        return Ok(None);
    }
    let prefix = input[start];
    match prefix {
        b'+' | b'-' | b':' => {
            let Some((body, end)) = line(
                input,
                start + 1,
                if prefix == b':' { 40 } else { MAX_BULK_LEN },
            )?
            else {
                return Ok(None);
            };
            let frame = match prefix {
                b'+' => Parsed::Simple(body),
                b'-' => Parsed::Error(body),
                _ => Parsed::Integer(
                    std::str::from_utf8(body)
                        .map_err(|_| ParseError::InvalidFrame)?
                        .parse::<i64>()
                        .map_err(|_| ParseError::InvalidFrame)?,
                ),
            };
            Ok(Some((frame, end)))
        }
        b'$' => {
            let Some((body, data_start)) = line(input, start + 1, 40)? else {
                return Ok(None);
            };
            let Some(len) = length(body, MAX_BULK_LEN)? else {
                return Ok(Some((Parsed::Bulk(None), data_start)));
            };
            let end = data_start
                .checked_add(len)
                .and_then(|n| n.checked_add(2))
                .ok_or(ParseError::TooLarge)?;
            if end > input.len() {
                return Ok(None);
            }
            if &input[end - 2..end] != b"\r\n" {
                return Err(ParseError::InvalidFrame);
            }
            Ok(Some((Parsed::Bulk(Some(&input[data_start..end - 2])), end)))
        }
        b'*' => {
            let Some((body, mut cursor)) = line(input, start + 1, 40)? else {
                return Ok(None);
            };
            let Some(count) = length(body, MAX_ARRAY_COUNT)? else {
                return Ok(Some((Parsed::NullArray, cursor)));
            };
            let mut frames = Vec::with_capacity(count);
            for _ in 0..count {
                let Some((frame, end)) = parse_at(input, cursor, depth + 1)? else {
                    return Ok(None);
                };
                frames.push(frame);
                cursor = end;
            }
            Ok(Some((Parsed::Array(frames), cursor)))
        }
        _ => Err(ParseError::InvalidFrame),
    }
}
