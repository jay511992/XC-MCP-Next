use crate::{invalid, operation};
use xcmcp_core::ToolError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Gb18030,
}

impl TextEncoding {
    /// Stable wire label used by the C++ workspace tools.
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16Le => "utf-16-le",
            Self::Utf16Be => "utf-16-be",
            Self::Gb18030 => "gb18030",
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Newline {
    Lf,
    CrLf,
    Cr,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextDocument {
    pub text: String,
    pub encoding: TextEncoding,
    pub bom: bool,
    pub newline: Newline,
}

/// Platform codec is injected for GB18030. The crate does not silently replace
/// unrepresentable data or claim Windows code-page conversion on non-Windows hosts.
pub trait LegacyCodec: Send + Sync {
    fn decode_gb18030(&self, input: &[u8]) -> Result<String, ToolError>;
    fn encode_gb18030(&self, input: &str) -> Result<Vec<u8>, ToolError>;
}

pub fn decode(bytes: &[u8], gb18030: Option<&dyn LegacyCodec>) -> Result<TextDocument, ToolError> {
    let (encoding, bom, content) = if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        (TextEncoding::Utf8, true, &bytes[3..])
    } else if bytes.starts_with(&[0xff, 0xfe]) {
        (TextEncoding::Utf16Le, true, &bytes[2..])
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        (TextEncoding::Utf16Be, true, &bytes[2..])
    } else if std::str::from_utf8(bytes).is_ok() {
        (TextEncoding::Utf8, false, bytes)
    } else {
        (TextEncoding::Gb18030, false, bytes)
    };
    let text = match encoding {
        TextEncoding::Utf8 => std::str::from_utf8(content)
            .map_err(|_| invalid("Invalid UTF-8 text"))?
            .to_owned(),
        TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
            if content.len() % 2 != 0 {
                return Err(invalid("Odd-length UTF-16 text"));
            }
            let words = content.chunks_exact(2).map(|b| {
                if encoding == TextEncoding::Utf16Le {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                }
            });
            char::decode_utf16(words)
                .collect::<Result<String, _>>()
                .map_err(|_| invalid("Invalid UTF-16 text"))?
        }
        TextEncoding::Gb18030 => gb18030
            .ok_or_else(|| operation("GB18030 codec is unavailable"))?
            .decode_gb18030(content)?,
    };
    if text.contains('\0') {
        return Err(invalid("Binary file is not text"));
    }
    Ok(TextDocument {
        newline: detect_newline(&text),
        text,
        encoding,
        bom,
    })
}

pub fn encode(
    document: &TextDocument,
    gb18030: Option<&dyn LegacyCodec>,
) -> Result<Vec<u8>, ToolError> {
    if document.text.contains('\0') {
        return Err(invalid("Binary file is not text"));
    }
    let normalized = normalize_newlines(&document.text, document.newline);
    let mut bytes = match document.encoding {
        TextEncoding::Utf8 => normalized.into_bytes(),
        TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(normalized.len() * 2);
            for unit in normalized.encode_utf16() {
                let encoded = if document.encoding == TextEncoding::Utf16Le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                };
                out.extend_from_slice(&encoded);
            }
            out
        }
        TextEncoding::Gb18030 => gb18030
            .ok_or_else(|| operation("GB18030 codec is unavailable"))?
            .encode_gb18030(&normalized)?,
    };
    if document.bom {
        let marker: &[u8] = match document.encoding {
            TextEncoding::Utf8 => &[0xef, 0xbb, 0xbf],
            TextEncoding::Utf16Le => &[0xff, 0xfe],
            TextEncoding::Utf16Be => &[0xfe, 0xff],
            TextEncoding::Gb18030 => &[],
        };
        let mut result = marker.to_vec();
        result.append(&mut bytes);
        bytes = result;
    }
    Ok(bytes)
}

fn detect_newline(text: &str) -> Newline {
    if text.contains("\r\n") {
        Newline::CrLf
    } else {
        Newline::Lf
    }
}
fn normalize_newlines(text: &str, newline: Newline) -> String {
    let lf = text.replace("\r\n", "\n").replace('\r', "\n");
    match newline {
        Newline::Lf => lf,
        Newline::CrLf => lf.replace('\n', "\r\n"),
        Newline::Cr => lf,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf_encodings_preserve_bom_and_newline() {
        let bytes = b"\xef\xbb\xbfhello\r\nworld\r\n";
        let document = decode(bytes, None).unwrap();
        assert_eq!(document.newline, Newline::CrLf);
        assert_eq!(encode(&document, None).unwrap(), bytes);
        let wide = TextDocument {
            text: "A\n😀".into(),
            encoding: TextEncoding::Utf16Be,
            bom: true,
            newline: Newline::Lf,
        };
        let roundtrip = decode(&encode(&wide, None).unwrap(), None).unwrap();
        assert_eq!(roundtrip, wide);
    }

    #[test]
    fn malformed_and_unsupported_encodings_fail_explicitly() {
        assert!(decode(&[0xff, 0xfe, 0x00], None).is_err());
        assert!(decode(&[0xff], None).is_err());
    }

    #[test]
    fn decoded_nul_is_binary_and_cr_only_text_writes_lf() {
        assert!(decode(b"text\0binary", None).is_err());
        let document = decode(b"first\rsecond", None).unwrap();
        assert_eq!(document.newline, Newline::Lf);
        assert_eq!(encode(&document, None).unwrap(), b"first\nsecond");

        let invalid = TextDocument {
            text: "text\0binary".into(),
            encoding: TextEncoding::Utf8,
            bom: false,
            newline: Newline::Lf,
        };
        assert!(encode(&invalid, None).is_err());
    }
}
