pub(super) fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if let Some(decoded) = decode_bom_prefixed_text(bytes) {
        return decoded;
    }

    bytes
        .iter()
        .map(|byte| decode_pdf_doc_encoding_byte(*byte))
        .collect()
}

fn decode_bom_prefixed_text(bytes: &[u8]) -> Option<String> {
    match bytes {
        [0xFE, 0xFF, rest @ ..] => Some(decode_utf16_bytes(rest, Utf16Endian::Big)),
        [0xFF, 0xFE, rest @ ..] => Some(decode_utf16_bytes(rest, Utf16Endian::Little)),
        [0xEF, 0xBB, 0xBF, rest @ ..] => Some(String::from_utf8_lossy(rest).into_owned()),
        _ => None,
    }
}

fn decode_utf16_bytes(bytes: &[u8], endian: Utf16Endian) -> String {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    let code_units = chunks
        .iter()
        .map(|chunk| match endian {
            Utf16Endian::Big => u16::from_be_bytes(*chunk),
            Utf16Endian::Little => u16::from_le_bytes(*chunk),
        })
        .collect::<Vec<_>>();

    let mut decoded = String::from_utf16_lossy(&code_units);
    if !remainder.is_empty() {
        decoded.push('\u{FFFD}');
    }
    decoded
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Utf16Endian {
    Big,
    Little,
}

fn decode_pdf_doc_encoding_byte(byte: u8) -> char {
    match byte {
        0x18 => '\u{02D8}',
        0x19 => '\u{02C7}',
        0x1A => '\u{02C6}',
        0x1B => '\u{02D9}',
        0x1C => '\u{02DD}',
        0x1D => '\u{02DB}',
        0x1E => '\u{02DA}',
        0x1F => '\u{02DC}',
        0x7F => '\u{FFFD}',
        0x80 => '\u{2022}',
        0x81 => '\u{2020}',
        0x82 => '\u{2021}',
        0x83 => '\u{2026}',
        0x84 => '\u{2014}',
        0x85 => '\u{2013}',
        0x86 => '\u{0192}',
        0x87 => '\u{2044}',
        0x88 => '\u{2039}',
        0x89 => '\u{203A}',
        0x8A => '\u{2212}',
        0x8B => '\u{2030}',
        0x8C => '\u{201E}',
        0x8D => '\u{201C}',
        0x8E => '\u{201D}',
        0x8F => '\u{2018}',
        0x90 => '\u{2019}',
        0x91 => '\u{201A}',
        0x92 => '\u{2122}',
        0x93 => '\u{FB01}',
        0x94 => '\u{FB02}',
        0x95 => '\u{0141}',
        0x96 => '\u{0152}',
        0x97 => '\u{0160}',
        0x98 => '\u{0178}',
        0x99 => '\u{017D}',
        0x9A => '\u{0131}',
        0x9B => '\u{0142}',
        0x9C => '\u{0153}',
        0x9D => '\u{0161}',
        0x9E => '\u{017E}',
        0x9F | 0xAD => '\u{FFFD}',
        0xA0 => '\u{20AC}',
        _ => byte as char,
    }
}

#[cfg(test)]
mod tests {
    use super::decode_pdf_text_string;

    #[test]
    fn decode_pdf_text_string_decodes_bom_and_pdfdoc_encoding() {
        let cases: &[(&str, &[u8], &str)] = &[
            (
                "UTF-16BE with BOM",
                &[0xFE, 0xFF, 0x30, 0x42, 0x30, 0x44, 0x30, 0x46, 0x30, 0x48],
                "あいうえ",
            ),
            (
                "Truncated odd-length UTF-16BE with BOM",
                &[0xFE, 0xFF, 0x00, b'A', 0x00],
                "A\u{FFFD}",
            ),
            ("ASCII in PDFDocEncoding without BOM", b"outline", "outline"),
            (
                "PDFDocEncoding smart quotes without BOM",
                &[0x8D, b'A', 0x8E],
                "\u{201C}A\u{201D}",
            ),
            ("PDFDocEncoding control byte 0x16", &[0x16], "\u{0016}"),
            (
                "PDFDocEncoding euro 0xA0 and undefined 0x9F/0xAD",
                &[0xA0, 0x9F, 0xAD],
                "\u{20AC}\u{FFFD}\u{FFFD}",
            ),
        ];

        for (name, bytes, expected) in cases {
            assert_eq!(decode_pdf_text_string(bytes), *expected, "{name}");
        }
    }
}
