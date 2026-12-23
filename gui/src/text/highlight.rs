//! Syntax colors for the config file editor: YAML, TOML and Java `.properties`.
//!
//! Each line is cut into spans (key, string, comment, constant, section, plain) that cover the
//! whole line in order, with a little state carried between lines (YAML block scalars, TOML
//! multi-line strings, `.properties` continuation lines). The spans become markdown for a
//! `StyledText` drawn under the editor's text, so every character keeps the position the text
//! field gives it: only colors are added, nothing is moved, dropped or added.

use std::ops::Range;

use crate::ui::view::escape_markdown_into;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Yaml,
    Toml,
    Properties,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Plain,
    Key,
    Str,
    Comment,
    /// Numbers, booleans, null, dates.
    Const,
    /// TOML `[tables]`, YAML document markers, anchors, aliases, tags and block scalar headers.
    Section,
}

/// The language of a file by its name, if it is one that gets colors.
pub fn lang_for(path: &str) -> Option<Lang> {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    match ext {
        "yml" | "yaml" => Some(Lang::Yaml),
        "toml" => Some(Lang::Toml),
        "properties" | "lang" => Some(Lang::Properties),
        _ => None,
    }
}

fn color(kind: Kind, dark: bool) -> Option<&'static str> {
    Some(match (kind, dark) {
        (Kind::Plain, _) => return None,
        (Kind::Key, true) => "#5aa2e6",
        (Kind::Key, false) => "#0b5cad",
        (Kind::Str, true) => "#d69d78",
        (Kind::Str, false) => "#a3411b",
        (Kind::Comment, true) => "#8a8a8a",
        (Kind::Comment, false) => "#7a7a7a",
        (Kind::Const, true) => "#c08ad8",
        (Kind::Const, false) => "#8a2bb0",
        (Kind::Section, true) => "#d8c26a",
        (Kind::Section, false) => "#8a6400",
    })
}

type Spans = Vec<(Kind, Range<usize>)>;

fn push(out: &mut Spans, kind: Kind, r: Range<usize>) {
    if r.is_empty() {
        return;
    }
    if let Some((k, last)) = out.last_mut()
        && *k == kind
        && last.end == r.start
    {
        last.end = r.end;
        return;
    }
    out.push((kind, r));
}

/// State carried from one line to the next.
#[derive(Default)]
struct State {
    /// YAML: inside a block scalar (`|`, `>`) whose lines are indented past this column.
    block: Option<usize>,
    /// TOML: inside a multi-line string closed by this delimiter.
    multi: Option<&'static str>,
    /// `.properties`: the previous line ended in a line continuation.
    cont: bool,
}

/// The spans of every line of `text` (lines split at `\n`; a `\r` before it stays in the line).
pub fn spans(text: &str, lang: Lang) -> Vec<Spans> {
    let mut st = State::default();
    text.split('\n')
        .map(|line| {
            let mut out = Spans::new();
            match lang {
                Lang::Yaml => yaml_line(line, &mut st, &mut out),
                Lang::Toml => toml_line(line, &mut st, &mut out),
                Lang::Properties => props_line(line, &mut st, &mut out),
            }
            out
        })
        .collect()
}

/// Larger files are shown without colors: laying out the colored copy takes about 0.1 s per
/// 256 KB, which would make the editor stall each time typing pauses.
pub const MAX_COLORED: usize = 256 * 1024;

/// `text` as markdown for a `StyledText` with colors for `lang`, one paragraph per line; `None`
/// when it is over [`MAX_COLORED`] or the colored text could not be drawn exactly where the text
/// field draws it (tabs).
pub fn markdown(text: &str, lang: Lang, dark: bool) -> Option<String> {
    if text.len() > MAX_COLORED || text.contains('\t') {
        return None;
    }
    let mut md = String::with_capacity(text.len() * 3 / 2 + 64);
    for (i, (line, spans)) in text.split('\n').zip(spans(text, lang)).enumerate() {
        if i > 0 {
            md.push_str("\n\n");
        }
        let start = md.len();
        let mut leading = true;
        for (kind, r) in spans {
            let part = &line[r];
            match color(kind, dark) {
                // Leading spaces stay outside the tag so they still become no-break spaces.
                Some(c) if !part.trim().is_empty() => {
                    let lead = part.len() - part.trim_start().len();
                    escape_markdown_into(&part[..lead], &mut leading, &mut md);
                    md.push_str("<font color=\"");
                    md.push_str(c);
                    md.push_str("\">");
                    escape_markdown_into(&part[lead..], &mut leading, &mut md);
                    md.push_str("</font>");
                }
                _ => escape_markdown_into(part, &mut leading, &mut md),
            }
        }
        if md.len() == start {
            md.push('\u{a0}');
        }
    }
    Some(md)
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t' || b[i] == b'\r') {
        i += 1;
    }
    i
}

/// End (exclusive) of a quoted string starting at `i`: `"` with backslash escapes, `'` with `''`
/// as an escaped quote (YAML) when `doubled` is set. Runs to the end of the line when unclosed.
fn quoted_end(b: &[u8], i: usize, doubled: bool) -> usize {
    let q = b[i];
    let mut j = i + 1;
    while j < b.len() {
        if q == b'"' && b[j] == b'\\' {
            j += 2;
            continue;
        }
        if b[j] == q {
            if q == b'\'' && doubled && b.get(j + 1) == Some(&b'\'') {
                j += 2;
                continue;
            }
            return j + 1;
        }
        j += 1;
    }
    b.len()
}

fn is_const(word: &str) -> bool {
    let w = word.trim();
    if w.is_empty() {
        return false;
    }
    let lower = w.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off" | "inf" | "+inf" | "-inf" | "nan" | ".inf" | "-.inf" | ".nan"
    ) {
        return true;
    }
    let digits = w.strip_prefix(['+', '-']).unwrap_or(w);
    digits.starts_with(|c: char| c.is_ascii_digit())
        && digits.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-' | '+'))
}

// ---- YAML -------------------------------------------------------------------------------------

fn yaml_line(line: &str, st: &mut State, out: &mut Spans) {
    let b = line.as_bytes();
    let ind = indent(line);
    if let Some(col) = st.block {
        if line.trim().is_empty() || ind > col {
            push(out, Kind::Str, 0..line.len());
            return;
        }
        st.block = None;
    }
    push(out, Kind::Plain, 0..ind);
    let mut i = ind;
    if i >= b.len() {
        return;
    }
    if b[i] == b'#' {
        push(out, Kind::Comment, i..b.len());
        return;
    }
    let rest = &line[i..];
    if rest.starts_with("---") || rest.starts_with("...") {
        let after = rest.as_bytes().get(3);
        if after.is_none_or(|c| *c == b' ' || *c == b'\r') {
            push(out, Kind::Section, i..i + 3);
            yaml_value(line, i + 3, ind, st, out);
            return;
        }
    }
    // List markers: "- ", "- - ".
    while i < b.len() && b[i] == b'-' && (i + 1 == b.len() || b[i + 1] == b' ') {
        push(out, Kind::Plain, i..i + 1);
        let j = skip_ws(b, i + 1);
        push(out, Kind::Plain, i + 1..j);
        i = j;
    }
    if i >= b.len() {
        return;
    }
    if b[i] == b'#' {
        push(out, Kind::Comment, i..b.len());
        return;
    }
    let key_col = i;
    if let Some((key_end, colon)) = yaml_key(b, i) {
        push(out, Kind::Key, i..key_end);
        push(out, Kind::Plain, key_end..colon + 1);
        yaml_value(line, colon + 1, key_col, st, out);
    } else {
        yaml_value(line, i, key_col, st, out);
    }
}

/// A mapping key at `i`: (end of the key text, index of its `:`).
fn yaml_key(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let colon_ok = |j: usize| b.get(j) == Some(&b':') && b.get(j + 1).is_none_or(|c| *c == b' ' || *c == b'\r');
    match b[i] {
        b'"' | b'\'' => {
            let end = quoted_end(b, i, true);
            let j = skip_ws(b, end);
            colon_ok(j).then_some((end, j))
        }
        b'[' | b'{' | b'&' | b'*' | b'!' | b'|' | b'>' | b'%' | b'@' | b'`' => None,
        _ => {
            let mut j = i;
            while j < b.len() {
                if colon_ok(j) {
                    let mut end = j;
                    while end > i && b[end - 1] == b' ' {
                        end -= 1;
                    }
                    return Some((end, j));
                }
                if b[j] == b'#' && j > i && b[j - 1] == b' ' {
                    return None;
                }
                j += 1;
            }
            None
        }
    }
}

/// The value part of a YAML line from `i`; `col` is the column of the node it belongs to.
fn yaml_value(line: &str, i: usize, col: usize, st: &mut State, out: &mut Spans) {
    let b = line.as_bytes();
    let mut i = skip_ws(b, i);
    push(out, Kind::Plain, out.last().map_or(0, |s| s.1.end)..i);
    // Anchors, aliases and tags before the value.
    while i < b.len() && matches!(b[i], b'&' | b'*' | b'!') {
        let mut j = i;
        while j < b.len() && b[j] != b' ' {
            j += 1;
        }
        push(out, Kind::Section, i..j);
        let k = skip_ws(b, j);
        push(out, Kind::Plain, j..k);
        i = k;
    }
    if i >= b.len() {
        return;
    }
    match b[i] {
        b'#' => push(out, Kind::Comment, i..b.len()),
        b'|' | b'>' => {
            let mut j = i + 1;
            while j < b.len() && matches!(b[j], b'+' | b'-' | b'0'..=b'9') {
                j += 1;
            }
            push(out, Kind::Section, i..j);
            yaml_tail(b, j, out);
            st.block = Some(col);
        }
        b'"' | b'\'' => {
            let end = quoted_end(b, i, true);
            push(out, Kind::Str, i..end);
            yaml_tail(b, end, out);
        }
        b'[' | b'{' => flow(b, i, Lang::Yaml, out),
        _ => {
            // A plain scalar runs up to a comment (" #").
            let mut end = b.len();
            let mut j = i;
            while j < b.len() {
                if b[j] == b'#' && b[j - 1] == b' ' {
                    end = j;
                    break;
                }
                j += 1;
            }
            let mut vend = end;
            while vend > i && matches!(b[vend - 1], b' ' | b'\r') {
                vend -= 1;
            }
            let kind = if is_const(&line[i..vend]) { Kind::Const } else { Kind::Str };
            push(out, kind, i..vend);
            push(out, Kind::Plain, vend..end);
            push(out, Kind::Comment, end..b.len());
        }
    }
}

/// After a value: spaces and an optional comment; anything else stays plain.
fn yaml_tail(b: &[u8], i: usize, out: &mut Spans) {
    let j = skip_ws(b, i);
    push(out, Kind::Plain, i..j);
    if j < b.len() && b[j] == b'#' {
        push(out, Kind::Comment, j..b.len());
    } else {
        push(out, Kind::Plain, j..b.len());
    }
}

/// Flow collections (`[a, b]`, `{k: v}`) and TOML values from `i` to the end of the line.
fn flow(b: &[u8], mut i: usize, lang: Lang, out: &mut Spans) {
    let toml = lang == Lang::Toml;
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'[' | b']' | b'{' | b'}' | b',' | b'=' | b':' => {
                push(out, Kind::Plain, i..i + 1);
                i += 1;
            }
            b'#' if toml || i == 0 || matches!(b[i - 1], b' ' | b',' | b'[' | b'{') => {
                push(out, Kind::Comment, i..b.len());
                return;
            }
            b'"' | b'\'' => {
                let end = quoted_end(b, i, !toml);
                push(out, Kind::Str, i..end);
                i = end;
            }
            _ => {
                let mut j = i;
                while j < b.len() && !matches!(b[j], b'[' | b']' | b'{' | b'}' | b',' | b'#' | b'"' | b'\'') {
                    if toml && matches!(b[j], b' ' | b'\t' | b'=' | b'\r') {
                        break;
                    }
                    if !toml && b[j] == b':' && b.get(j + 1).is_none_or(|c| *c == b' ') {
                        break;
                    }
                    j += 1;
                }
                // A character that cannot start a word here (a `#` inside a YAML word) is one.
                if j == i {
                    j = i + 1;
                }
                let word = std::str::from_utf8(&b[i..j]).unwrap_or("");
                let mut wend = j;
                while wend > i && b[wend - 1] == b' ' {
                    wend -= 1;
                }
                let next = skip_ws(b, j);
                let is_key = (toml && b.get(next) == Some(&b'=')) || (!toml && b.get(j) == Some(&b':'));
                let kind = if is_key {
                    Kind::Key
                } else if is_const(word) {
                    Kind::Const
                } else if toml {
                    Kind::Plain
                } else {
                    Kind::Str
                };
                push(out, kind, i..wend);
                push(out, Kind::Plain, wend..j);
                i = j;
            }
        }
    }
}

// ---- TOML -------------------------------------------------------------------------------------

fn toml_line(line: &str, st: &mut State, out: &mut Spans) {
    let b = line.as_bytes();
    let mut i = 0;
    if let Some(delim) = st.multi {
        match line.find(delim) {
            Some(p) => {
                // `""""` closes with the extra quote inside the string.
                let mut end = p + 3;
                while end < b.len() && b[end] == delim.as_bytes()[0] {
                    end += 1;
                }
                push(out, Kind::Str, 0..end);
                st.multi = None;
                i = end;
            }
            None => {
                push(out, Kind::Str, 0..b.len());
                return;
            }
        }
        toml_value(b, i, st, out);
        return;
    }
    let j = skip_ws(b, i);
    push(out, Kind::Plain, i..j);
    i = j;
    if i >= b.len() {
        return;
    }
    match b[i] {
        b'#' => push(out, Kind::Comment, i..b.len()),
        b'[' => {
            let close = if b.get(i + 1) == Some(&b'[') { "]]" } else { "]" };
            let end = line[i..].find(close).map_or(b.len(), |p| i + p + close.len());
            push(out, Kind::Section, i..end);
            toml_value(b, end, st, out);
        }
        _ => match toml_key(b, i) {
            Some(eq) => {
                toml_key_spans(b, i, eq, out);
                push(out, Kind::Plain, eq..eq + 1);
                toml_value(b, eq + 1, st, out);
            }
            None => toml_value(b, i, st, out),
        },
    }
}

/// The index of the `=` after a (dotted, maybe quoted) key starting at `i`.
fn toml_key(b: &[u8], mut i: usize) -> Option<usize> {
    loop {
        i = skip_ws(b, i);
        match b.get(i)? {
            b'"' | b'\'' => i = quoted_end(b, i, false),
            c if c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-' => {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'-') {
                    i += 1;
                }
            }
            _ => return None,
        }
        i = skip_ws(b, i);
        match b.get(i)? {
            b'.' => i += 1,
            b'=' => return Some(i),
            _ => return None,
        }
    }
}

fn toml_key_spans(b: &[u8], i: usize, eq: usize, out: &mut Spans) {
    let mut j = i;
    while j < eq {
        match b[j] {
            b' ' | b'\t' | b'.' => {
                push(out, Kind::Plain, j..j + 1);
                j += 1;
            }
            b'"' | b'\'' => {
                let end = quoted_end(b, j, false).min(eq);
                push(out, Kind::Key, j..end);
                j = end;
            }
            _ => {
                let s = j;
                while j < eq && !matches!(b[j], b' ' | b'\t' | b'.') {
                    j += 1;
                }
                push(out, Kind::Key, s..j);
            }
        }
    }
}

/// A TOML value from `i`; opens a multi-line string that is not closed on this line.
fn toml_value(b: &[u8], i: usize, st: &mut State, out: &mut Spans) {
    let mut i = i;
    while i < b.len() {
        let rest = &b[i..];
        let delim = if rest.starts_with(b"\"\"\"") {
            Some("\"\"\"")
        } else if rest.starts_with(b"'''") {
            Some("'''")
        } else {
            None
        };
        if let Some(d) = delim {
            let body = &b[i + 3..];
            match body.windows(3).position(|w| w == d.as_bytes()) {
                Some(p) => {
                    let mut end = i + 3 + p + 3;
                    while end < b.len() && b[end] == d.as_bytes()[0] {
                        end += 1;
                    }
                    push(out, Kind::Str, i..end);
                    i = end;
                    continue;
                }
                None => {
                    push(out, Kind::Str, i..b.len());
                    st.multi = Some(d);
                    return;
                }
            }
        }
        // Up to the next multi-line string opener, if any.
        let next = (i..b.len())
            .find(|&k| {
                (b[k..].starts_with(b"\"\"\"") || b[k..].starts_with(b"'''")) && !in_string_or_comment(b, i, k)
            })
            .unwrap_or(b.len());
        let mut part = Spans::new();
        flow(&b[..next], i, Lang::Toml, &mut part);
        let commented = part.last().is_some_and(|(k, _)| *k == Kind::Comment);
        for (k, r) in part {
            push(out, k, r);
        }
        if commented {
            push(out, Kind::Comment, next..b.len());
            return;
        }
        i = next;
    }
}

/// Whether position `k` lies inside a single-line string or a comment that starts at or after `i`.
fn in_string_or_comment(b: &[u8], mut i: usize, k: usize) -> bool {
    while i < k {
        match b[i] {
            b'#' => return true,
            b'"' | b'\'' => {
                let end = quoted_end(b, i, false);
                if end > k {
                    return true;
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    false
}

// ---- .properties ------------------------------------------------------------------------------

fn ends_in_continuation(line: &str) -> bool {
    let t = line.trim_end_matches('\r');
    (t.len() - t.trim_end_matches('\\').len()) % 2 == 1
}

fn props_line(line: &str, st: &mut State, out: &mut Spans) {
    let b = line.as_bytes();
    if st.cont {
        push(out, Kind::Str, 0..b.len());
        st.cont = ends_in_continuation(line);
        return;
    }
    let i = skip_ws(b, 0);
    push(out, Kind::Plain, 0..i);
    if i >= b.len() {
        return;
    }
    if b[i] == b'#' || b[i] == b'!' {
        push(out, Kind::Comment, i..b.len());
        return;
    }
    let mut j = i;
    while j < b.len() && !matches!(b[j], b'=' | b':' | b' ' | b'\t' | b'\r') {
        j += if b[j] == b'\\' { 2 } else { 1 };
    }
    let j = j.min(b.len());
    push(out, Kind::Key, i..j);
    let mut k = skip_ws(b, j);
    if k < b.len() && (b[k] == b'=' || b[k] == b':') {
        k = skip_ws(b, k + 1);
    }
    push(out, Kind::Plain, j..k);
    push(out, Kind::Str, k..b.len());
    st.cont = ends_in_continuation(line);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str, lang: Lang) -> Vec<Vec<(Kind, String)>> {
        let lines: Vec<&str> = text.split('\n').collect();
        spans(text, lang)
            .into_iter()
            .zip(lines)
            .map(|(s, l)| s.into_iter().filter(|(k, _)| *k != Kind::Plain).map(|(k, r)| (k, l[r].to_string())).collect())
            .collect()
    }

    fn covers(text: &str, lang: Lang) {
        for (line, s) in text.split('\n').zip(spans(text, lang)) {
            let mut at = 0;
            for (_, r) in &s {
                assert_eq!(r.start, at, "gap in {line:?}: {s:?}");
                at = r.end;
            }
            assert_eq!(at, line.len(), "line not covered: {line:?} {s:?}");
        }
    }

    use Kind::*;

    #[test]
    fn yaml_keys_strings_comments() {
        let t = "# 維護模式\nmaintenance:\n  enabled: false # 註解\n  version-text: \"&c維護中\"\n  motd: 伺服器 維護中\n  list:\n    - a: 1\n    - 'it''s'\nmsg: |\n  第一行\n\n  第二行\nnext: &x [a, 1, \"b\"]\nother: *x";
        let s = show(t, Lang::Yaml);
        assert_eq!(s[0], vec![(Comment, "# 維護模式".into())]);
        assert_eq!(s[1], vec![(Key, "maintenance".into())]);
        assert_eq!(s[2], vec![(Key, "enabled".into()), (Const, "false".into()), (Comment, "# 註解".into())]);
        assert_eq!(s[3], vec![(Key, "version-text".into()), (Str, "\"&c維護中\"".into())]);
        assert_eq!(s[4], vec![(Key, "motd".into()), (Str, "伺服器 維護中".into())]);
        assert_eq!(s[6], vec![(Key, "a".into()), (Const, "1".into())]);
        assert_eq!(s[7], vec![(Str, "'it''s'".into())]);
        assert_eq!(s[8], vec![(Key, "msg".into()), (Section, "|".into())]);
        assert_eq!(s[9], vec![(Str, "  第一行".into())]);
        assert_eq!(s[11], vec![(Str, "  第二行".into())]);
        assert_eq!(s[12], vec![(Key, "next".into()), (Section, "&x".into()), (Str, "a".into()), (Const, "1".into()), (Str, "\"b\"".into())]);
        assert_eq!(s[13], vec![(Key, "other".into()), (Section, "*x".into())]);
        covers(t, Lang::Yaml);
    }

    #[test]
    fn yaml_odd_lines() {
        let t = "---\nurl: http://x:1/a#b\nk:v\n\"q k\": 2\n-\n- \nkey: # only\n  : x\r\nwin: yes\r\n";
        covers(t, Lang::Yaml);
        let s = show(t, Lang::Yaml);
        assert_eq!(s[0], vec![(Section, "---".into())]);
        assert_eq!(s[1], vec![(Key, "url".into()), (Str, "http://x:1/a#b".into())]);
        assert_eq!(s[2], vec![(Str, "k:v".into())]);
        assert_eq!(s[3], vec![(Key, "\"q k\"".into()), (Const, "2".into())]);
        assert_eq!(s[6], vec![(Key, "key".into()), (Comment, "# only".into())]);
        assert_eq!(s[8], vec![(Key, "win".into()), (Const, "yes".into())]);
    }

    #[test]
    fn toml_tables_and_strings() {
        let t = "# c\n[server]\nname = \"大廳\" # x\nport = 25565\n\"a b\".c = true\n[[forced-hosts]]\nlist = [\n  \"a\", 'b', # c\n]\ndesc = \"\"\"\n多行 # 不是註解\n\"\"\"\nt = { x = 1, y = \"z\" }\nd = 1979-05-27T07:32:00Z";
        covers(t, Lang::Toml);
        let s = show(t, Lang::Toml);
        assert_eq!(s[1], vec![(Section, "[server]".into())]);
        assert_eq!(s[2], vec![(Key, "name".into()), (Str, "\"大廳\"".into()), (Comment, "# x".into())]);
        assert_eq!(s[3], vec![(Key, "port".into()), (Const, "25565".into())]);
        assert_eq!(s[4], vec![(Key, "\"a b\"".into()), (Key, "c".into()), (Const, "true".into())]);
        assert_eq!(s[5], vec![(Section, "[[forced-hosts]]".into())]);
        assert_eq!(s[7], vec![(Str, "\"a\"".into()), (Str, "'b'".into()), (Comment, "# c".into())]);
        assert_eq!(s[9], vec![(Key, "desc".into()), (Str, "\"\"\"".into())]);
        assert_eq!(s[10], vec![(Str, "多行 # 不是註解".into())]);
        assert_eq!(s[11], vec![(Str, "\"\"\"".into())]);
        assert_eq!(s[12], vec![(Key, "t".into()), (Key, "x".into()), (Const, "1".into()), (Key, "y".into()), (Str, "\"z\"".into())]);
        assert_eq!(s[13], vec![(Key, "d".into()), (Const, "1979-05-27T07:32:00Z".into())]);
    }

    #[test]
    fn properties_lines() {
        let t = "#Minecraft server properties\n! bang\nmotd=歡迎 = 你\nkey\\=x : v\nlong = a \\\n  b\nempty=\n  spaced key  value";
        covers(t, Lang::Properties);
        let s = show(t, Lang::Properties);
        assert_eq!(s[0], vec![(Comment, "#Minecraft server properties".into())]);
        assert_eq!(s[1], vec![(Comment, "! bang".into())]);
        assert_eq!(s[2], vec![(Key, "motd".into()), (Str, "歡迎 = 你".into())]);
        assert_eq!(s[3], vec![(Key, "key\\=x".into()), (Str, "v".into())]);
        assert_eq!(s[5], vec![(Str, "  b".into())]);
        assert_eq!(s[6], vec![(Key, "empty".into())]);
        assert_eq!(s[7], vec![(Key, "spaced".into()), (Str, "key  value".into())]);
    }

    #[test]
    fn markdown_parses_and_keeps_text() {
        let t = "a:\n  - \"x*y_z`\" # <b>&amp;\n\n  b: [1, 2]\n";
        let md = markdown(t, Lang::Yaml, true).unwrap();
        assert_eq!(md.matches("\n\n").count(), t.matches('\n').count());
        assert!(slint::StyledText::from_markdown(&md).is_ok());
        assert!(markdown("a:\tb", Lang::Yaml, true).is_none());
        assert!(markdown(&"a: b\n".repeat(MAX_COLORED / 5 + 1), Lang::Yaml, true).is_none());
        assert_eq!(lang_for("plugins/x/config.YML"), Some(Lang::Yaml));
        assert_eq!(lang_for("velocity.toml"), Some(Lang::Toml));
        assert_eq!(lang_for("server.properties"), Some(Lang::Properties));
        assert_eq!(lang_for("a.json"), None);
        assert_eq!(lang_for("Makefile"), None);
    }

    #[test]
    fn never_panics_on_junk() {
        let junk = ["\"", "'", "[", "{", "- \"", "a: '", "\"\"\"", "x = '''", "[[", "k = [\"a", "\\", "a\\", "- - - ", ": :", "#", "&", "!!str", "a: |-2", "a: >+", "é: ü", "key = \"\"\"a\"\"\"\"", "x=\"\\"];
        for j in junk {
            for lang in [Lang::Yaml, Lang::Toml, Lang::Properties] {
                covers(j, lang);
                let md = markdown(j, lang, false).unwrap();
                assert!(slint::StyledText::from_markdown(&md).is_ok(), "{j:?} {lang:?}");
            }
        }
    }
}

#[cfg(test)]
mod timing {
    /// `cargo test --release timing -- --ignored --nocapture`: time the largest file that gets colors.
    #[test]
    #[ignore]
    fn one_megabyte() {
        let block = "section:\n  key: \"值 value\" # 註解\n  list: [a, 1, true]\n  - item: 中文字串\n";
        let text = block.repeat(super::MAX_COLORED / block.len());
        for lang in [super::Lang::Yaml, super::Lang::Toml, super::Lang::Properties] {
            let t = std::time::Instant::now();
            let md = super::markdown(&text, lang, true).unwrap();
            let a = t.elapsed();
            let st = slint::StyledText::from_markdown(&md).unwrap();
            println!("{lang:?}: {} bytes, spans+markdown {:?}, parse {:?}", text.len(), a, t.elapsed() - a);
            drop(st);
        }
    }
}
