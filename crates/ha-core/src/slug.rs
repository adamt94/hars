//! HA's `util.slugify`.

/// HA's `slugify`: lowercase ASCII, other runs become `_`, trimmed;
/// letters are transliterated, and nothing left is `unknown`
/// (but `""` stays `""`).
pub fn slugify(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    // python-slugify replaces literal quotes before NFKD. Apostrophes
    // introduced later by transliteration or references disappear instead.
    let mut source = std::borrow::Cow::Borrowed(text);
    if !text.is_ascii() || text.contains('\'') {
        let mut ascii = String::with_capacity(text.len());
        let mut append = |byte: u8| ascii.push(byte as char);
        for c in text.chars() {
            if c.is_ascii() {
                append(if c == '\'' { b'-' } else { c as u8 });
                continue;
            }
            let cp = c as usize;
            if (0xac00..=0xd7a3).contains(&cp) {
                // Unicode Hangul syllable decomposition (NFKD). Store only the
                // Jamo fragments instead of all 11,172 possible syllables.
                let syllable = cp - 0xac00;
                fragment(0x1100 + syllable / 588, &mut append);
                fragment(0x1161 + syllable % 588 / 28, &mut append);
                if syllable % 28 != 0 {
                    fragment(0x11a7 + syllable % 28, &mut append)
                }
            } else {
                fragment(cp, &mut append)
            }
        }
        source = std::borrow::Cow::Owned(ascii);
    }
    if source.contains('&') {
        for pass in [Pass::Named, Pass::Decimal, Pass::Hex] {
            if let Some(decoded) = decode(&source, pass) {
                source = std::borrow::Cow::Owned(decoded)
            }
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut sep = false;
    let mut comma = false;
    let mut append = |byte: u8| {
        if byte == b'\'' {
            return;
        }
        // A comma only disappears between two digits.
        if comma {
            sep = !byte.is_ascii_digit();
            comma = false;
        }
        if byte == b',' && !sep && out.as_bytes().last().is_some_and(u8::is_ascii_digit) {
            comma = true;
        } else if byte.is_ascii_alphanumeric() {
            if sep && !out.is_empty() {
                out.push('_')
            }
            sep = false;
            out.push(byte.to_ascii_lowercase() as char);
        } else {
            sep = true
        }
    };
    for c in source.chars() {
        if c.is_ascii() {
            append(c as u8)
        } else {
            lookup(format!("#{}", c as u32).as_bytes())
                .unwrap_or(b"_")
                .iter()
                .copied()
                .for_each(&mut append)
        }
    }
    if out.is_empty() {
        "unknown".into()
    } else {
        out
    }
}

/// scripts/vectors/slug.py stores a page count, an index by high bytes
/// of each code point, 256 little-endian offsets per distinct page and a
/// pool of length-prefixed ASCII strings.
fn fragment(cp: usize, append: &mut impl FnMut(u8)) {
    const DATA: &[u8] = include_bytes!("slug.bin");
    const PAGES: usize = 1 + 0x1100;
    let page = DATA[1 + (cp >> 8)] as usize;
    let pos = PAGES + page * 512 + 2 * (cp & 255);
    let offset = u16::from_le_bytes([DATA[pos], DATA[pos + 1]]) as usize;
    let start = PAGES + DATA[0] as usize * 512 + offset;
    for &byte in &DATA[start + 1..][..DATA[start] as usize] {
        append(byte)
    }
}

/// HTML4 names and numeric references are decoded after transliteration.
/// The generated records use an 8-byte zero-padded key and 6-byte result.
fn lookup(key: &[u8]) -> Option<&'static [u8]> {
    const REFS: &[u8] = include_bytes!("slug_refs.bin");
    let mut padded = [0; 8];
    padded.get_mut(..key.len())?.copy_from_slice(key);
    let (mut lo, mut hi) = (0, REFS.len() / 14);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let row = &REFS[mid * 14..][..14];
        match row[..8].cmp(&padded) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                let bytes = &row[8..];
                return Some(&bytes[..bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len())]);
            }
        }
    }
    None
}

#[derive(Clone, Copy)]
enum Pass {
    Named,
    Decimal,
    Hex,
}

/// HA substitutes names, decimal numbers, then hex numbers. If a number
/// is out of range the whole corresponding substitution is discarded.
fn decode(text: &str, pass: Pass) -> Option<String> {
    let mut out = String::new();
    let mut start = 0;
    for (i, _) in text.match_indices('&') {
        let tail = &text[i + 1..];
        let n = tail
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == b'#')
            .count();
        if tail.as_bytes().get(n) != Some(&b';') {
            continue;
        }
        let key = &tail[..n];
        let ch = match pass {
            Pass::Named => {
                if key.starts_with('#') {
                    continue;
                }
                let Some(bytes) = lookup(key.as_bytes()) else {
                    continue;
                };
                std::str::from_utf8(bytes).ok()?.chars().next()?
            }
            Pass::Decimal | Pass::Hex => {
                let (prefix, radix) = match pass {
                    Pass::Decimal => ("#", 10),
                    _ => ("#x", 16),
                };
                let Some(digits) = key.strip_prefix(prefix) else {
                    continue;
                };
                if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                    continue;
                }
                if radix == 10 && digits.len() > 4300 {
                    return None;
                }
                let code = u32::from_str_radix(digits, radix).ok()?;
                if code > 0x10ffff {
                    return None;
                }
                char::from_u32(code).unwrap_or('_')
            }
        };
        out.push_str(&text[start..i]);
        out.push(ch);
        start = i + n + 2;
    }
    if start == 0 {
        return None;
    }
    out.push_str(&text[start..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_and_numeric_separators_match_ha() {
        let cases: std::collections::BTreeMap<String, String> =
            serde_json::from_str(include_str!("slug_cases.json")).unwrap();
        for (name, expected) in cases {
            assert_eq!(slugify(&name), expected, "{name}");
        }
    }

    /// As Home Assistant 2026.6.1's `slugify` answers.
    #[test]
    fn signs_are_spelled_as_unidecode_spells_them() {
        for (text, slug) in [
            ("Cas\u{e9}ta\u{ae} Wireless", "caseta_r_wireless"),
            ("a\u{a9}b", "a_c_b"),
            ("\u{ae} b\u{ae}", "r_b_r"),
            ("Hub\u{2122} 2", "hubtm_2"),
            ("90\u{b0} m\u{b2}", "90deg_m2"),
        ] {
            assert_eq!(slugify(text), slug, "{text}");
        }
    }
}
