//! UTF-16 position mapping and `file://` URI helpers for LSP.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub fn offset_to_position(text: &str, byte_offset: usize) -> (u32, u32) {
    let mut offset = byte_offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let mut line: u32 = 0;
    let mut line_start = 0usize;
    for (index, byte) in text.bytes().enumerate() {
        if index >= offset {
            break;
        }
        if byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    let character: usize = text[line_start..offset]
        .chars()
        .map(char::len_utf16)
        .sum();
    (line, character as u32)
}

/// Byte offset of a zero-based LSP UTF-16 `(line, character)`.
/// Returns `None` when the line does not exist or the character splits a
/// surrogate pair.
pub fn position_to_byte(text: &str, line: u32, character: u32) -> Option<usize> {
    let mut current_line = 0u32;
    let mut line_start = 0usize;
    for (index, byte) in text.bytes().enumerate() {
        if current_line == line {
            break;
        }
        if byte == b'\n' {
            current_line += 1;
            line_start = index + 1;
        }
    }
    if current_line != line {
        return None;
    }
    let mut line_end = text[line_start..]
        .find('\n')
        .map(|relative| line_start + relative)
        .unwrap_or(text.len());
    if line_end > line_start && text.as_bytes()[line_end - 1] == b'\r' {
        line_end -= 1;
    }
    let slice = &text[line_start..line_end];
    let mut column = 0u32;
    for (relative, ch) in slice.char_indices() {
        let width = ch.len_utf16() as u32;
        if column == character {
            return Some(line_start + relative);
        }
        if column < character && character < column + width {
            return None;
        }
        column += width;
    }
    if column == character || character > column {
        return Some(line_start + slice.len());
    }
    None
}

pub fn range_from_bytes(text: &str, start: usize, end: usize) -> Value {
    let start = start.min(text.len());
    let end = end.max(start).min(text.len());
    let (sl, sc) = offset_to_position(text, start);
    let (el, ec) = offset_to_position(text, end);
    json!({
        "start": { "line": sl, "character": sc },
        "end": { "line": el, "character": ec }
    })
}

pub fn zero_range() -> Value {
    json!({
        "start": { "line": 0, "character": 0 },
        "end": { "line": 0, "character": 0 }
    })
}

pub fn byte_to_utf16(text: &str, byte_offset: usize) -> usize {
    let mut offset = byte_offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    text[..offset].chars().map(char::len_utf16).sum()
}

pub fn utf16_to_byte(text: &str, offset: usize) -> Option<usize> {
    let mut column = 0usize;
    for (byte, ch) in text.char_indices() {
        if column == offset {
            return Some(byte);
        }
        let width = ch.len_utf16();
        if column < offset && offset < column + width {
            return None;
        }
        column += width;
    }
    (column == offset).then_some(text.len())
}

pub fn is_ident_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// Identifier token covering `byte_offset` (or ending at it) in `text`.
pub fn word_range_at(text: &str, byte_offset: usize) -> Option<(usize, usize)> {
    let offset = byte_offset.min(text.len());
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut start = offset;
    while start > 0 {
        let prev = text[..start].chars().next_back()?;
        if is_ident_char(prev) {
            start -= prev.len_utf8();
        } else {
            break;
        }
    }
    let mut end = offset;
    while end < text.len() {
        let ch = text[end..].chars().next()?;
        if is_ident_char(ch) {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    if start == end {
        if start == 0 {
            return None;
        }
        // Cursor right after a word but before a non-ident char: prefer left.
        let prev = text[..start].chars().next_back()?;
        if is_ident_char(prev) {
            let new_start = start - prev.len_utf8();
            return Some((new_start, start));
        }
        return None;
    }
    Some((start, end))
}

pub fn path_to_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let text = absolute.to_string_lossy().replace('\\', "/");
    let mut encoded = String::new();
    for byte in text.as_bytes() {
        let ch = *byte as char;
        let keep = byte.is_ascii_alphanumeric()
            || matches!(ch, '/' | '-' | '.' | '_' | '~' | ':');
        if keep {
            encoded.push(ch);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let decoded = percent_decode(rest)?;
    let mut path = decoded;
    if cfg!(windows) {
        let bytes = path.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            path = path[1..].to_string();
        }
    }
    Some(PathBuf::from(path))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_value(bytes[index + 1])?;
            let lo = hex_value(bytes[index + 2])?;
            out.push((hi << 4) | lo);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_positions_handle_unicode() {
        let text = "let s = \"中文😀\";\nlet y = 1;";
        let tiny = text.find('😀').unwrap();
        assert_eq!(offset_to_position(text, tiny), (0, 11));
        let after = tiny + '😀'.len_utf8();
        assert_eq!(offset_to_position(text, after), (0, 13));
        assert_eq!(position_to_byte(text, 0, 11), Some(tiny));
        assert_eq!(position_to_byte(text, 0, 12), None);
        let second_line = text.find("let y = 1;").unwrap();
        assert_eq!(position_to_byte(text, 1, 3), Some(second_line + 3));
    }

    #[test]
    fn uri_roundtrip_encodes_spaces() {
        let path = PathBuf::from("/tmp/wang lsp/中文.wang");
        let uri = path_to_uri(&path);
        assert!(uri.starts_with("file:///"));
        assert_eq!(uri_to_path(&uri), Some(path));
    }
}