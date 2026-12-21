//! Minecraft console colors: ANSI SGR sequences (what Paper and Velocity print with
//! `-Dterminal.ansi=true`) and `§` formatting codes (command replies and plugin messages), turned into colored runs.

/// Colors of the `§0`–`§f` codes.
const MC: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0x00, 0x00, 0xAA],
    [0x00, 0xAA, 0x00],
    [0x00, 0xAA, 0xAA],
    [0xAA, 0x00, 0x00],
    [0xAA, 0x00, 0xAA],
    [0xFF, 0xAA, 0x00],
    [0xAA, 0xAA, 0xAA],
    [0x55, 0x55, 0x55],
    [0x55, 0x55, 0xFF],
    [0x55, 0xFF, 0x55],
    [0x55, 0xFF, 0xFF],
    [0xFF, 0x55, 0x55],
    [0xFF, 0x55, 0xFF],
    [0xFF, 0xFF, 0x55],
    [0xFF, 0xFF, 0xFF],
];

/// ANSI colors 0–7 and their bright forms 8–15, in the order of the `§` codes they come from.
const ANSI: [usize; 16] = [0, 4, 2, 6, 1, 5, 3, 7, 8, 12, 10, 14, 9, 13, 11, 15];

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Style {
    pub color: Option<[u8; 3]>,
    pub underline: bool,
    /// ANSI bold, shown as the bright form of a basic color (as terminals do); not drawn bold.
    bold: bool,
    /// The basic ANSI color 0–7 in use, made bright while bold.
    basic: Option<u8>,
}

/// True when the line holds an escape character or a `§` code.
pub fn has_codes(s: &str) -> bool {
    s.contains('\x1b') || s.contains('§')
}

/// The text without escape sequences and `§` codes.
pub fn strip(s: &str) -> String {
    if !has_codes(s) {
        return s.to_string();
    }
    runs(s).into_iter().map(|(_, t)| t).collect()
}

/// The line as runs of text with one style each. Escape sequences other than colors are
/// dropped; a `§` not followed by a code stays as written.
pub fn runs(s: &str) -> Vec<(Style, String)> {
    let mut out: Vec<(Style, String)> = Vec::new();
    let mut style = Style::default();
    let mut text = String::new();
    let mut chars = s.chars().peekable();
    let flush = |out: &mut Vec<(Style, String)>, text: &mut String, style: Style| {
        if !text.is_empty() {
            match out.last_mut() {
                Some((st, t)) if *st == style => t.push_str(text),
                _ => out.push((style, std::mem::take(text))),
            }
            text.clear();
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.peek() != Some(&'[') {
                    chars.next(); // a two-character escape
                    continue;
                }
                chars.next();
                let mut params = String::new();
                let mut fin = None;
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        fin = Some(c);
                        break;
                    }
                    params.push(c);
                }
                if fin == Some('m') {
                    let mut next = style;
                    sgr(&params, &mut next);
                    if next != style {
                        flush(&mut out, &mut text, style);
                        style = next;
                    }
                }
            }
            '§' => {
                let Some(&code) = chars.peek() else {
                    text.push(c);
                    continue;
                };
                let code = code.to_ascii_lowercase();
                let mut next = style;
                if let Some(i) = code.to_digit(16) {
                    next = Style { color: Some(MC[i as usize]), ..Style::default() };
                } else if code == 'x' {
                    // §x§r§r§g§g§b§b
                    let mut look = chars.clone();
                    look.next();
                    let mut hex = String::new();
                    for _ in 0..6 {
                        match (look.next(), look.next()) {
                            (Some('§'), Some(h)) if h.is_ascii_hexdigit() => hex.push(h),
                            _ => break,
                        }
                    }
                    if hex.len() == 6 {
                        let v = u32::from_str_radix(&hex, 16).unwrap_or(0);
                        next = Style { color: Some([(v >> 16) as u8, (v >> 8) as u8, v as u8]), ..Style::default() };
                        chars = look;
                        flush(&mut out, &mut text, style);
                        style = next;
                        continue;
                    }
                } else if code == 'r' {
                    next = Style::default();
                } else if code == 'n' {
                    next.underline = true;
                } else if !matches!(code, 'k' | 'l' | 'm' | 'o') {
                    text.push(c);
                    continue;
                }
                chars.next();
                if next != style {
                    flush(&mut out, &mut text, style);
                    style = next;
                }
            }
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    flush(&mut out, &mut text, style);
    out
}

/// Apply the parameters of one SGR sequence (`ESC [ params m`).
fn sgr(params: &str, st: &mut Style) {
    let p: Vec<u32> = params.split([';', ':']).map(|x| x.parse().unwrap_or(0)).collect();
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            0 => *st = Style::default(),
            1 => st.bold = true,
            22 => st.bold = false,
            4 => st.underline = true,
            24 => st.underline = false,
            n @ 30..=37 => st.basic = Some((n - 30) as u8),
            n @ 90..=97 => {
                st.basic = None;
                st.color = Some(MC[ANSI[(n - 90 + 8) as usize]]);
            }
            39 => {
                st.basic = None;
                st.color = None;
            }
            38 | 48 => {
                let fg = p[i] == 38;
                let color = match p.get(i + 1) {
                    Some(5) => {
                        let c = p.get(i + 2).map(|&n| xterm(n));
                        i += 2;
                        c
                    }
                    Some(2) => {
                        let g = |k: usize| p.get(i + k).copied().unwrap_or(0).min(255) as u8;
                        let c = Some([g(2), g(3), g(4)]);
                        i += 4;
                        c
                    }
                    _ => None,
                };
                if fg && color.is_some() {
                    st.basic = None;
                    st.color = color;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if let Some(n) = st.basic {
        st.color = Some(MC[ANSI[n as usize + if st.bold { 8 } else { 0 }]]);
    }
}

/// A color of the xterm 256-color palette.
fn xterm(n: u32) -> [u8; 3] {
    match n {
        0..=15 => MC[ANSI[n as usize]],
        16..=231 => {
            let n = n - 16;
            let v = |x: u32| if x == 0 { 0 } else { (55 + x * 40) as u8 };
            [v(n / 36), v(n / 6 % 6), v(n % 6)]
        }
        _ => {
            let g = (8 + (n.min(255) - 232) * 10) as u8;
            [g, g, g]
        }
    }
}

/// The color as `#rrggbb`, moved toward the text color when it would be hard to read on the
/// window background (black on the dark palette, white or yellow on the light one).
pub fn readable(c: [u8; 3], dark: bool) -> String {
    let lum = |c: [u8; 3]| (0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32) / 255.0;
    let l = lum(c);
    let (target, limit, ok) = if dark { (255.0, 0.45, l >= 0.45) } else { (0.0, 0.55, l <= 0.55) };
    let c = if ok {
        c
    } else {
        // Mix with white (dark palette) or black (light palette) until the brightness is at the limit.
        let t = if dark { (limit - l) / (1.0 - l) } else { (l - limit) / l };
        c.map(|x| (x as f32 + (target - x as f32) * t.clamp(0.0, 1.0)).round() as u8)
    };
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(s: &str) -> Vec<(Option<[u8; 3]>, &'static str)> {
        runs(s).into_iter().map(|(st, t)| (st.color, &*Box::leak(t.into_boxed_str()))).collect()
    }

    #[test]
    fn section_codes() {
        assert_eq!(
            colors("§aThere are §c0§a of §x§f§f§0§0§0§0max"),
            [(Some(MC[10]), "There are "), (Some(MC[12]), "0"), (Some(MC[10]), " of "), (Some([255, 0, 0]), "max")]
        );
        assert_eq!(strip("§lbold§r plain § alone §z"), "bold plain § alone §z");
        assert_eq!(colors("a§"), [(None, "a§")]);
        let r = runs("§nunder§r x");
        assert!(r[0].0.underline && !r[1].0.underline);
    }

    #[test]
    fn ansi_sequences() {
        assert_eq!(colors("\x1b[31mred\x1b[0m plain"), [(Some(MC[4]), "red"), (None, " plain")]);
        assert_eq!(colors("\x1b[38;2;1;2;3mx\x1b[39my"), [(Some([1, 2, 3]), "x"), (None, "y")]);
        assert_eq!(colors("\x1b[38;5;196mx"), [(Some([255, 0, 0]), "x")]);
        assert_eq!(colors("\x1b[48;2;9;9;9;93mx"), [(Some(MC[14]), "x")]);
        // bold makes a basic color bright, as in terminals; `ESC[m` resets
        assert_eq!(colors("\x1b[33;1mw\x1b[mx\x1b[31mr\x1b[1mR\x1b[22mr"), [(Some(MC[14]), "w"), (None, "x"), (Some(MC[4]), "r"), (Some(MC[12]), "R"), (Some(MC[4]), "r")]);
        assert_eq!(strip("\x1b[2K\x1b[1;33mwarn\x1b[m\r"), "warn");
        assert_eq!(strip("\x1b[38;2;1;2"), "");
        assert_eq!(strip("plain [12:00 INFO]: hi"), "plain [12:00 INFO]: hi");
    }

    #[test]
    fn readable_colors() {
        assert_eq!(readable([0x55, 0xFF, 0x55], true), "#55ff55");
        assert_ne!(readable([0, 0, 0], true), "#000000");
        assert_ne!(readable([0xFF, 0xFF, 0x55], false), "#ffff55");
        assert_eq!(readable([0xAA, 0, 0], false), "#aa0000");
    }

    #[test]
    fn never_panics_on_junk() {
        for s in ["\x1b", "\x1b[", "§", "§x§f", "\x1b[38;5", "\x1b[38;2;999;-1;x", "中文§a中\x1b[31m文"] {
            let _ = runs(s);
        }
    }
}
