use std::fmt::Write as _;

use super::{EditCommand, EditError, newline};

pub(super) fn transform(command: EditCommand, source: &str) -> Result<String, EditError> {
    use EditCommand::*;
    Ok(match command {
        Uppercase => source.to_uppercase(),
        Lowercase => source.to_lowercase(),
        Titlecase => titlecase(source),
        EncodeUnicodeEscapes => encode_unicode(source),
        DecodeUnicodeEscapes => decode_unicode(source)?,
        PrettyJson | CompactJson => layout_json(source, command == PrettyJson)?,
        _ => source.to_string(),
    })
}

fn titlecase(source: &str) -> String {
    let mut result = String::with_capacity(source.len());
    let mut first = true;
    for character in source.chars() {
        if character.is_alphanumeric() {
            if first {
                result.extend(character.to_uppercase());
            } else {
                result.extend(character.to_lowercase());
            }
            first = false;
        } else {
            result.push(character);
            if character != '\'' && character != '’' {
                first = true;
            }
        }
    }
    result
}

fn encode_unicode(source: &str) -> String {
    let mut result = String::with_capacity(source.len());
    for character in source.chars() {
        if character.is_ascii() {
            result.push(character);
        } else {
            for unit in character.encode_utf16(&mut [0; 2]) {
                write!(result, "\\u{unit:04x}").expect("write to string");
            }
        }
    }
    result
}

fn decode_unicode(source: &str) -> Result<String, EditError> {
    let mut result = String::with_capacity(source.len());
    let mut offset = 0;
    while offset < source.len() {
        let rest = &source[offset..];
        if rest.starts_with("\\\\") {
            result.push_str("\\\\");
            offset += 2;
        } else if rest.starts_with("\\u") || rest.starts_with("\\U") {
            let (mut scalar, length) = escape_scalar(rest)?;
            offset += length;
            if (0xd800..=0xdbff).contains(&scalar) {
                let (low, length) = escape_scalar(&source[offset..])?;
                if !(0xdc00..=0xdfff).contains(&low) {
                    return Err(EditError::Unicode);
                }
                scalar = 0x10000 + ((scalar - 0xd800) << 10) + low - 0xdc00;
                offset += length;
            }
            result.push(char::from_u32(scalar).ok_or(EditError::Unicode)?);
        } else {
            let character = rest.chars().next().expect("nonempty suffix");
            result.push(character);
            offset += character.len_utf8();
        }
    }
    Ok(result)
}

fn escape_scalar(source: &str) -> Result<(u32, usize), EditError> {
    let (digits, consumed) = if let Some(rest) = source.strip_prefix("\\u{") {
        let close = rest.find('}').ok_or(EditError::Unicode)?;
        if !(1..=6).contains(&close) {
            return Err(EditError::Unicode);
        }
        (&rest[..close], 4 + close)
    } else {
        let length = if source.starts_with("\\u") {
            4
        } else if source.starts_with("\\U") {
            8
        } else {
            return Err(EditError::Unicode);
        };
        (
            source.get(2..2 + length).ok_or(EditError::Unicode)?,
            2 + length,
        )
    };
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(EditError::Unicode);
    }
    let scalar = u32::from_str_radix(digits, 16).map_err(|_| EditError::Unicode)?;
    Ok((scalar, consumed))
}

fn layout_json(source: &str, pretty: bool) -> Result<String, EditError> {
    // Validate separately so formatting retains numeric spelling and duplicate object keys.
    serde_json::from_str::<serde_json::Value>(source).map_err(|_| EditError::Json)?;
    let mut compact = String::with_capacity(source.len());
    let mut quoted = false;
    let mut escaped = false;
    for character in source.chars() {
        if quoted {
            compact.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                quoted = false;
            }
        } else if character == '"' {
            compact.push(character);
            quoted = true;
        } else if !character.is_ascii_whitespace() {
            compact.push(character);
        }
    }
    if !pretty {
        return Ok(compact);
    }
    let eol = newline(source);
    let mut result = String::with_capacity(compact.len());
    let mut depth = 0;
    let mut characters = compact.chars().peekable();
    quoted = false;
    while let Some(character) = characters.next() {
        if quoted {
            result.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                quoted = false;
            }
            continue;
        }
        match character {
            '"' => {
                result.push(character);
                quoted = true;
            }
            '{' | '[' => {
                result.push(character);
                depth += 1;
                if !matches!(characters.peek(), Some('}' | ']')) {
                    indent(&mut result, depth, eol);
                }
            }
            '}' | ']' => {
                depth -= 1;
                if !result.ends_with(['{', '[']) {
                    indent(&mut result, depth, eol);
                }
                result.push(character);
            }
            ',' => {
                result.push(',');
                indent(&mut result, depth, eol);
            }
            ':' => result.push_str(": "),
            _ => result.push(character),
        }
    }
    if source.ends_with('\n') {
        result.push_str(eol);
    }
    Ok(result)
}

fn indent(result: &mut String, depth: usize, eol: &str) {
    result.push_str(eol);
    for _ in 0..depth {
        result.push_str("  ");
    }
}
