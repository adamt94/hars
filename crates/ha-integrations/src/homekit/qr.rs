//! The setup code as a QR code (`Accessory.xhm_uri` and PyQRCode's `svg`).
//! What it says is always 20 characters, so there is one kind of code to
//! draw: version 2 at the highest level of correction.

use std::fmt::Write;

const SIZE: usize = 25;
const DATA: usize = 16;
const CORRECTION: usize = 28;
/// The characters it can say, by their number.
const CHARACTERS: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

type Rows = [[bool; SIZE]; SIZE];

/// `xhm_uri`. `code` is `XXX-XX-XXX`.
pub(super) fn uri(category: u8, code: &str, setup_id: &str) -> Option<String> {
    let digits: String = code.chars().filter(|c| *c != '-').collect();
    let code: u64 = digits.parse().ok()?;
    // Version 0, over IP.
    let mut left = u64::from(category) << 31 | 2 << 27 | code & 0x7ff_ffff;
    let mut said = [b'0'; 9];
    for c in said.iter_mut().rev() {
        *c = CHARACTERS[(left % 36) as usize];
        left /= 36;
    }
    let said = std::str::from_utf8(&said).ok()?;
    Some(format!("X-HM://{said}{setup_id}"))
}

/// The picture, or `None` for a text it isn't for.
pub(super) fn svg(text: &str) -> Option<String> {
    let rows = draw(text)?;
    // Five to a module, and a margin of four modules.
    let side = (SIZE + 8) * 5;
    let mut svg = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <svg xmlns=\"http://www.w3.org/2000/svg\" height=\"{side}\" width=\"{side}\">\
         <path fill=\"#FFF\" d=\"M0 0h{side}v{side}H0z\"/>\
         <path transform=\"scale(5)\" fill=\"#000\" d=\""
    );
    for (y, row) in rows.iter().enumerate() {
        for (x, _) in row.iter().enumerate().filter(|(_, dark)| **dark) {
            let _ = write!(svg, "M{} {}h1v1h-1z", x + 4, y + 4);
        }
    }
    svg.push_str("\"/></svg>");
    Some(svg)
}

/// Multiplied in GF(2⁸).
fn times(a: u8, b: u8) -> u8 {
    let (mut a, mut product) = (u16::from(a), 0);
    for bit in 0..8 {
        if b >> bit & 1 == 1 {
            product ^= a;
        }
        a <<= 1;
        if a & 0x100 != 0 {
            a ^= 0x11d;
        }
    }
    product as u8
}

fn codewords(text: &str) -> Option<[u8; DATA + CORRECTION]> {
    if text.len() != 20 {
        return None;
    }
    let mut numbers = [0; 20];
    for (number, c) in numbers.iter_mut().zip(text.bytes()) {
        *number = CHARACTERS.iter().position(|known| *known == c)? as u128;
    }
    // Alphanumeric, 20 of them, and two in 11 bits. With the four zeros
    // that end it, it is full but for one bit.
    let mut bits: u128 = 0b0010 << 9 | 20;
    for two in numbers.chunks(2) {
        bits = bits << 11 | (two[0] * 45 + two[1]);
    }
    let mut all = [0; DATA + CORRECTION];
    all[..DATA].copy_from_slice(&(bits << 5).to_be_bytes());
    // The generator's coefficients after the first: x - 2^i, multiplied.
    let mut generator = [0; CORRECTION];
    generator[CORRECTION - 1] = 1;
    let mut root = 1;
    for _ in 0..CORRECTION {
        for i in 0..CORRECTION {
            generator[i] = times(generator[i], root);
            if let Some(next) = generator.get(i + 1) {
                generator[i] ^= *next;
            }
        }
        root = times(root, 2);
    }
    let mut rest = [0; CORRECTION];
    for word in &all[..DATA] {
        let factor = word ^ rest[0];
        rest.copy_within(1.., 0);
        rest[CORRECTION - 1] = 0;
        for (rest, by) in rest.iter_mut().zip(generator) {
            *rest ^= times(by, factor);
        }
    }
    all[DATA..].copy_from_slice(&rest);
    Some(all)
}

/// Whether the pattern has the module turned.
fn turns(mask: u32, x: usize, y: usize) -> bool {
    0 == match mask {
        0 => (x + y) % 2,
        1 => y % 2,
        2 => x % 3,
        3 => (x + y) % 3,
        4 => (y / 2 + x / 3) % 2,
        5 => x * y % 2 + x * y % 3,
        6 => (x * y % 2 + x * y % 3) % 2,
        _ => ((x + y) % 2 + x * y % 3) % 2,
    }
}

/// How hard it is to read.
fn penalty(rows: &Rows) -> usize {
    let mut all = 0;
    for across in [true, false] {
        let at = |a: usize, b: usize| if across { rows[a][b] } else { rows[b][a] };
        for a in 0..SIZE {
            let mut run = 0;
            for b in 0..SIZE {
                run = if b > 0 && at(a, b) == at(a, b - 1) {
                    run + 1
                } else {
                    1
                };
                all += match run {
                    5 => 3,
                    6.. => 1,
                    _ => 0,
                };
            }
            // What looks like a corner.
            for b in 0..=SIZE - 11 {
                let seen = (0..11).fold(0u32, |seen, i| seen << 1 | u32::from(at(a, b + i)));
                if seen == 0b101_1101_0000 || seen == 0b000_0101_1101 {
                    all += 40;
                }
            }
        }
    }
    for y in 1..SIZE {
        for x in 1..SIZE {
            let one = rows[y][x];
            if [rows[y - 1][x], rows[y][x - 1], rows[y - 1][x - 1]] == [one; 3] {
                all += 3;
            }
        }
    }
    let dark = rows.iter().flatten().filter(|dark| **dark).count();
    all + (dark * 20).abs_diff(SIZE * SIZE * 10) / (SIZE * SIZE) * 10
}

fn draw(text: &str) -> Option<Rows> {
    let words = codewords(text)?;
    let mut rows = [[false; SIZE]; SIZE];
    // What isn't data.
    let mut fixed = [[false; SIZE]; SIZE];
    let mut set = |x: usize, y: usize, dark: bool| {
        rows[y][x] = dark;
        fixed[y][x] = true;
    };
    for i in 0..SIZE {
        set(i, 6, i % 2 == 0);
        set(6, i, i % 2 == 0);
    }
    for (left, top) in [(0, 0), (SIZE - 7, 0), (0, SIZE - 7)] {
        // With a light edge around, and room for the format.
        for y in top.max(1) - 1..(top + 9).min(SIZE) {
            for x in left.max(1) - 1..(left + 9).min(SIZE) {
                let away = x.abs_diff(left + 3).max(y.abs_diff(top + 3));
                let format = top == 0 && y == 8 || left == 0 && x == 8;
                if away <= 4 || format && x != 6 && y != 6 {
                    set(x, y, away <= 3 && away != 2);
                }
            }
        }
    }
    for y in 16..21 {
        for x in 16..21 {
            set(x, y, x.abs_diff(18).max(y.abs_diff(18)) != 1);
        }
    }
    let mut bits = words
        .iter()
        .flat_map(|word| (0..8).rev().map(move |bit| word >> bit & 1 == 1));
    // Two columns at a time from the right, up and down in turn.
    let columns = (1..=SIZE / 2)
        .rev()
        .map(|n| if n > 3 { 2 * n } else { 2 * n - 1 });
    for (n, right) in columns.enumerate() {
        for i in 0..SIZE {
            let y = if n % 2 == 0 { SIZE - 1 - i } else { i };
            for x in [right, right - 1] {
                if !fixed[y][x] {
                    rows[y][x] = bits.next().unwrap_or(false);
                }
            }
        }
    }
    let masked = (0..8u32).map(|mask| {
        let mut rows = rows;
        for (y, row) in rows.iter_mut().enumerate() {
            for (x, dark) in row.iter_mut().enumerate() {
                *dark ^= !fixed[y][x] && turns(mask, x, y);
            }
        }
        // The level and the mask, with a check of their own.
        let format = 0b10 << 3 | mask;
        let rest = (0..5).rev().fold(format << 10, |rest, i| {
            if rest >> (i + 10) & 1 == 1 {
                rest ^ 0x537 << i
            } else {
                rest
            }
        });
        let format = (format << 10 | rest) ^ 0x5412;
        for i in 0..15 {
            let dark = format >> i & 1 == 1;
            let y = [0, 1, 2, 3, 4, 5, 7, 8].get(i).copied();
            rows[y.unwrap_or(SIZE + i - 15)][8] = dark;
            let x = [7, 5, 4, 3, 2, 1, 0].get(i.wrapping_sub(8)).copied();
            rows[8][x.unwrap_or(SIZE - 1 - i.min(7))] = dark;
        }
        rows[SIZE - 8][8] = true;
        rows
    });
    masked.min_by_key(penalty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn codes_are_drawn_as_by_home_assistant() {
        let all: Value = serde_json::from_str(include_str!("vectors/flow.json")).unwrap();
        for code in all["codes"].as_array().unwrap() {
            let text = |key: &str| code[key].as_str().unwrap();
            let category = code["category"].as_u64().unwrap() as u8;
            let uri = uri(category, text("pin"), text("setup_id")).unwrap();
            assert_eq!(uri, text("uri"));
            let rows = draw(&uri).unwrap();
            let rows: Vec<String> = rows
                .iter()
                .map(|row| row.iter().map(|d| if *d { '1' } else { '0' }).collect())
                .collect();
            let want: Vec<String> = serde_json::from_value(code["rows"].clone()).unwrap();
            assert_eq!(rows.join("\n"), want.join("\n"), "{uri}");
        }
        assert_eq!(svg("X-HM://0023ISYWYab12"), None);
        assert_eq!(svg("X-HM://"), None);
    }
}
