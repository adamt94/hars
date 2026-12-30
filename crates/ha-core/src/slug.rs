//! HA's `util.slugify`.

/// HA's `slugify`: lowercase ASCII, other runs become `_`, trimmed;
/// letters are transliterated, and nothing left is `unknown`
/// (but `""` stays `""`).
pub fn slugify(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut sep = false;
    let mut append = |byte: u8| {
        if byte.is_ascii_alphanumeric() {
            if sep && !out.is_empty() {
                out.push('_')
            }
            sep = false;
            out.push(byte.to_ascii_lowercase() as char);
        } else {
            sep = true
        }
    };
    for c in text.chars() {
        if c.is_ascii() {
            append(c as u8);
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

#[cfg(test)]
mod tests {
    use super::*;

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
