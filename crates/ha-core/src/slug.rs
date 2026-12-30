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
    for c in text.chars().flat_map(char::to_lowercase) {
        let ascii: &str = match c {
            'a'..='z' | '0'..='9' => {
                if sep && !out.is_empty() {
                    out.push('_');
                }
                sep = false;
                out.push(c);
                continue;
            }
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => "a",
            'æ' => "ae",
            'ç' | 'ć' | 'č' => "c",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' => "e",
            'ì' | 'í' | 'î' | 'ï' => "i",
            'ñ' | 'ń' | 'ň' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => "o",
            'œ' => "oe",
            'ß' => "ss",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' => "u",
            'ý' | 'ÿ' => "y",
            'ž' | 'ź' | 'ż' => "z",
            'š' | 'ś' => "s",
            'ł' => "l",
            'đ' | 'ð' => "d",
            'þ' => "th",
            'ř' => "r",
            '°' => "deg",
            '™' => "tm",
            '¹' => "1",
            '²' => "2",
            '³' => "3",
            // In brackets, which are no part of it but keep it apart.
            '®' | '©' => {
                if !out.is_empty() {
                    out.push('_');
                }
                out.push(if c == '®' { 'r' } else { 'c' });
                sep = true;
                continue;
            }
            // Keep punctuation and emoji as separators. Transliteration can
            // include word boundaries (notably after each Han character).
            c if c.is_alphabetic() => {
                let Some(word) = deunicode::deunicode_char(c) else {
                    sep = true;
                    continue;
                };
                for part in word.chars() {
                    if !part.is_ascii_alphanumeric() {
                        sep = true;
                        continue;
                    }
                    if sep && !out.is_empty() {
                        out.push('_');
                    }
                    out.push(part.to_ascii_lowercase());
                    sep = false;
                }
                continue;
            }
            _ => {
                sep = true;
                continue;
            }
        };
        if sep && !out.is_empty() {
            out.push('_');
        }
        sep = false;
        out.push_str(ascii);
    }
    if out.is_empty() {
        "unknown".into()
    } else {
        out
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
