use anstyle::{AnsiColor, Effects, Style};
use std::fmt::Write as _;

fn fg(c: AnsiColor) -> Style {
    Style::new().fg_color(Some(c.into()))
}

fn muted() -> Style {
    Style::new().dimmed()
}

fn code() -> Style {
    fg(AnsiColor::Yellow)
}

fn link() -> Style {
    fg(AnsiColor::Blue).underline()
}

fn heading(level: usize) -> Style {
    match level {
        1 => fg(AnsiColor::Magenta).bold().underline(),
        2 => fg(AnsiColor::Magenta).bold(),
        _ => Style::new().bold(),
    }
}

fn merge(base: Style, over: Style) -> Style {
    let effects: Effects = base.get_effects() | over.get_effects();
    Style::new()
        .fg_color(over.get_fg_color().or(base.get_fg_color()))
        .bg_color(over.get_bg_color().or(base.get_bg_color()))
        .effects(effects)
}

/// Renders markdown as ANSI-styled terminal text. Input must already be
/// display-sanitised: only the escapes added here reach the terminal.
pub fn render(src: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    render_lines(&lines).join("\n")
}

fn render_lines(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();

        if indent < 4 {
            if let Some((ch, n)) = fence_open(trimmed) {
                let (g, cs) = (muted(), code());
                i += 1;
                while i < lines.len() && !fence_close(lines[i], ch, n) {
                    let body = strip_indent(lines[i], indent);
                    out.push(format!("{g}│{g:#} {cs}{body}{cs:#}"));
                    i += 1;
                }
                i += 1;
                continue;
            }
            if trimmed.starts_with('>') {
                let mut inner = Vec::new();
                while i < lines.len() {
                    let t = lines[i].trim_start();
                    let Some(rest) = t.strip_prefix('>') else {
                        break;
                    };
                    inner.push(rest.strip_prefix(' ').unwrap_or(rest));
                    i += 1;
                }
                let g = muted();
                for l in render_lines(&inner) {
                    out.push(format!("{g}│{g:#} {l}"));
                }
                continue;
            }
            if let Some((level, text)) = atx_heading(trimmed) {
                out.push(inline(text, heading(level)));
                i += 1;
                continue;
            }
            if is_rule(trimmed) {
                let g = muted();
                out.push(format!("{g}{}{g:#}", "─".repeat(40)));
                i += 1;
                continue;
            }
            if let Some(aligns) = lines.get(i + 1).and_then(|d| table_delimiter(d)) {
                let header = split_row(trimmed);
                if header.len() == aligns.len() {
                    let mut rows = vec![header];
                    i += 2;
                    while i < lines.len() && is_table_row(lines[i]) {
                        rows.push(split_row(lines[i]));
                        i += 1;
                    }
                    out.extend(table(&rows, &aligns));
                    continue;
                }
            }
        }
        if !trimmed.is_empty() && indent < 4 && list_marker(trimmed).is_none() {
            if let Some(level) = lines.get(i + 1).and_then(|n| setext_level(n)) {
                out.push(inline(trimmed, heading(level)));
                i += 2;
                continue;
            }
        }
        if let Some((marker, rest)) = list_marker(trimmed) {
            out.push(format!("{}{}", &line[..indent], list_item(&marker, rest)));
            i += 1;
            continue;
        }
        out.push(inline(line, Style::new()));
        i += 1;
    }
    out
}

fn strip_indent(line: &str, n: usize) -> &str {
    let spaces = line.len() - line.trim_start_matches(' ').len();
    &line[spaces.min(n)..]
}

fn fence_open(t: &str) -> Option<(char, usize)> {
    let ch = t.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = t.chars().take_while(|c| *c == ch).count();
    (n >= 3 && !(ch == '`' && t[n..].contains('`'))).then_some((ch, n))
}

fn fence_close(line: &str, ch: char, n: usize) -> bool {
    let t = line.trim();
    t.chars().count() >= n && t.chars().all(|c| c == ch)
}

fn atx_heading(t: &str) -> Option<(usize, &str)> {
    let level = t.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &t[level..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let text = rest.trim();
    let text = match text.trim_end_matches('#') {
        s if s.is_empty() || s.ends_with(' ') => s.trim_end(),
        _ => text,
    };
    Some((level, text))
}

fn setext_level(next: &str) -> Option<usize> {
    let t = next.trim();
    if t.len() < 2 {
        return None;
    }
    if t.chars().all(|c| c == '=') {
        Some(1)
    } else if t.chars().all(|c| c == '-') {
        Some(2)
    } else {
        None
    }
}

fn is_rule(t: &str) -> bool {
    let compact: Vec<char> = t.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && ['-', '*', '_'].contains(&compact[0])
        && compact.iter().all(|c| *c == compact[0])
}

fn list_marker(t: &str) -> Option<(String, &str)> {
    let mut chars = t.chars();
    match chars.next()? {
        c @ ('-' | '*' | '+') => {
            let rest = &t[1..];
            (rest.starts_with(' ') || rest.is_empty()).then(|| (c.to_string(), rest.trim_start()))
        }
        c if c.is_ascii_digit() => {
            let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
            let after = &t[digits..];
            let delim = after.chars().next().filter(|c| *c == '.' || *c == ')')?;
            let rest = &after[1..];
            (digits <= 9 && (rest.starts_with(' ') || rest.is_empty()))
                .then(|| (format!("{}{delim}", &t[..digits]), rest.trim_start()))
        }
        _ => None,
    }
}

fn list_item(marker: &str, rest: &str) -> String {
    let bullet = fg(AnsiColor::Cyan);
    let m = if marker.len() == 1 { "•" } else { marker };
    let (task, rest) = if let Some(r) = rest.strip_prefix("[ ] ") {
        (format!("{}☐{:#} ", muted(), muted()), r)
    } else if let Some(r) = rest
        .strip_prefix("[x] ")
        .or_else(|| rest.strip_prefix("[X] "))
    {
        let g = fg(AnsiColor::Green);
        (format!("{g}☑{g:#} "), r)
    } else {
        (String::new(), rest)
    };
    format!("{bullet}{m}{bullet:#} {task}{}", inline(rest, Style::new()))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Align {
    None,
    Left,
    Center,
    Right,
}

/// Splits a GFM table row on unescaped pipes; `\|` becomes a literal pipe.
fn split_row(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = match t.strip_suffix('|') {
        Some(s) if !ends_escaped(s) => s,
        _ => t,
    };
    let mut cells = vec![String::new()];
    let mut chars = t.chars();
    while let Some(c) = chars.next() {
        let cell = cells.last_mut().expect("cells is never empty");
        match c {
            '\\' => match chars.next() {
                Some('|') => cell.push('|'),
                Some(n) => {
                    cell.push('\\');
                    cell.push(n);
                }
                None => cell.push('\\'),
            },
            '|' => cells.push(String::new()),
            _ => cell.push(c),
        }
    }
    cells.into_iter().map(|c| c.trim().to_string()).collect()
}

fn ends_escaped(s: &str) -> bool {
    s.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1
}

fn has_pipe(line: &str) -> bool {
    let mut escaped = false;
    for c in line.chars() {
        match c {
            '|' if !escaped => return true,
            '\\' => escaped = !escaped,
            _ => escaped = false,
        }
    }
    false
}

fn is_table_row(line: &str) -> bool {
    let t = line.trim_start();
    !t.is_empty() && line.len() - t.len() < 4 && !t.starts_with('>') && has_pipe(t)
}

/// The delimiter row under a table header (`|:--|:-:|--:|`): one alignment per column.
fn table_delimiter(line: &str) -> Option<Vec<Align>> {
    let t = line.trim();
    if !has_pipe(t) || line.len() - line.trim_start().len() >= 4 {
        return None;
    }
    split_row(t)
        .iter()
        .map(|c| {
            let dashes = c.trim_start_matches(':').trim_end_matches(':');
            if dashes.is_empty() || !dashes.chars().all(|d| d == '-') {
                return None;
            }
            Some(match (c.starts_with(':'), c.ends_with(':')) {
                (true, true) => Align::Center,
                (true, false) => Align::Left,
                (false, true) => Align::Right,
                (false, false) => Align::None,
            })
        })
        .collect()
}

/// Lays rows out as a bordered grid with the first row as the header. Rows
/// are padded or truncated to the header's column count.
fn table(rows: &[Vec<String>], aligns: &[Align]) -> Vec<String> {
    let g = muted();
    let cells: Vec<Vec<(String, usize)>> = rows
        .iter()
        .enumerate()
        .map(|(r, row)| {
            let base = if r == 0 {
                Style::new().bold()
            } else {
                Style::new()
            };
            (0..aligns.len())
                .map(|c| {
                    let s = inline(row.get(c).map_or("", String::as_str), base);
                    let w = display_width(&s);
                    (s, w)
                })
                .collect()
        })
        .collect();
    let widths: Vec<usize> = (0..aligns.len())
        .map(|c| cells.iter().map(|row| row[c].1).max().unwrap_or(0).max(1))
        .collect();
    let border = |l: &str, m: &str, r: &str| {
        let segs: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
        format!("{g}{l}{}{r}{g:#}", segs.join(m))
    };
    let mut out = vec![border("┌", "┬", "┐")];
    for (r, row) in cells.iter().enumerate() {
        let mut line = format!("{g}│{g:#}");
        for (c, (s, w)) in row.iter().enumerate() {
            let pad = widths[c] - w;
            let left = match aligns[c] {
                Align::Right => pad,
                Align::Center => pad / 2,
                Align::None | Align::Left => 0,
            };
            let right = pad - left;
            let _ = write!(
                line,
                " {}{s}{} {g}│{g:#}",
                " ".repeat(left),
                " ".repeat(right)
            );
        }
        out.push(line);
        if r == 0 {
            out.push(border("├", "┼", "┤"));
        }
    }
    out.push(border("└", "┴", "┘"));
    out
}

/// Terminal columns taken by `s`, skipping SGR escapes and counting East
/// Asian wide characters and emoji as two.
fn display_width(s: &str) -> usize {
    let mut w = 0;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().find(char::is_ascii_alphabetic);
            continue;
        }
        w += char_width(c);
    }
    w
}

const ZERO_WIDTH: &[(u32, u32)] = &[
    (0x0000, 0x001F),
    (0x007F, 0x009F),
    (0x0300, 0x036F),
    (0x1AB0, 0x1AFF),
    (0x1DC0, 0x1DFF),
    (0x200B, 0x200F),
    (0x20D0, 0x20FF),
    (0xFE00, 0xFE0F),
    (0xFE20, 0xFE2F),
];

const WIDE: &[(u32, u32)] = &[
    (0x1100, 0x115F),
    (0x2E80, 0x303E),
    (0x3041, 0x33FF),
    (0x3400, 0x4DBF),
    (0x4E00, 0x9FFF),
    (0xA000, 0xA4CF),
    (0xAC00, 0xD7A3),
    (0xF900, 0xFAFF),
    (0xFE30, 0xFE4F),
    (0xFF00, 0xFF60),
    (0xFFE0, 0xFFE6),
    (0x1F300, 0x1F64F),
    (0x1F680, 0x1F6FF),
    (0x1F900, 0x1F9FF),
    (0x20000, 0x3FFFD),
];

fn char_width(c: char) -> usize {
    let u = u32::from(c);
    let within = |t: &[(u32, u32)]| t.iter().any(|(a, b)| (*a..=*b).contains(&u));
    if within(ZERO_WIDTH) {
        0
    } else if within(WIDE) {
        2
    } else {
        1
    }
}

/// Inline spans: code, emphasis, strikethrough, links, images, autolinks and
/// backslash escapes. Each span re-applies `base` when it closes.
fn inline(text: &str, base: Style) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let _ = write!(out, "{base}");
    inline_into(&chars, base, &mut out);
    let _ = write!(out, "{base:#}");
    out
}

fn push_span(out: &mut String, base: Style, style: Style, body: &str) {
    let s = merge(base, style);
    let _ = write!(out, "{s}{body}{s:#}{base}");
}

fn inline_into(c: &[char], base: Style, out: &mut String) {
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' && c.get(i + 1).is_some_and(|n| n.is_ascii_punctuation()) {
            out.push(c[i + 1]);
            i += 2;
            continue;
        }
        if ch == '`' {
            let n = run(c, i, '`');
            if let Some(end) = find_backtick_close(c, i + n, n) {
                let body: String = c[i + n..end].iter().collect();
                let body = match body.strip_prefix(' ').and_then(|b| b.strip_suffix(' ')) {
                    Some(b) if !b.trim().is_empty() => b.to_string(),
                    _ => body,
                };
                push_span(out, base, code(), &body);
                i = end + n;
            } else {
                c[i..i + n].iter().for_each(|ch| out.push(*ch));
                i += n;
            }
            continue;
        }
        if ch == '!' && c.get(i + 1) == Some(&'[') {
            if let Some((alt, url, end)) = parse_link(c, i + 1) {
                let label = if alt.is_empty() {
                    "[image]".to_string()
                } else {
                    format!("[image: {alt}]")
                };
                push_span(out, base, muted(), &label);
                out.push(' ');
                push_span(out, base, link(), &url);
                i = end;
                continue;
            }
        }
        if ch == '[' {
            if let Some((label, url, end)) = parse_link(c, i) {
                let s = merge(base, link());
                let _ = write!(out, "{s}");
                inline_into(&label.chars().collect::<Vec<_>>(), s, out);
                let _ = write!(out, "{s:#}{base}");
                if !url.is_empty() && url != label {
                    push_span(out, base, muted(), &format!(" ({url})"));
                }
                i = end;
                continue;
            }
        }
        if ch == '<' {
            if let Some(end) = c[i + 1..].iter().position(|x| *x == '>') {
                let body: String = c[i + 1..i + 1 + end].iter().collect();
                if (body.starts_with("http://") || body.starts_with("https://"))
                    && !body.contains(char::is_whitespace)
                {
                    push_span(out, base, link(), &body);
                    i += end + 2;
                    continue;
                }
            }
        }
        if ch == '*' || ch == '_' || (ch == '~' && c.get(i + 1) == Some(&'~')) {
            if let Some((style, n, end)) = emphasis(c, i) {
                let s = merge(base, style);
                let _ = write!(out, "{s}");
                inline_into(&c[i + n..end], s, out);
                let _ = write!(out, "{s:#}{base}");
                i = end + n;
                continue;
            }
            let n = run(c, i, ch);
            c[i..i + n].iter().for_each(|ch| out.push(*ch));
            i += n;
            continue;
        }
        out.push(ch);
        i += 1;
    }
}

fn run(c: &[char], i: usize, ch: char) -> usize {
    c[i..].iter().take_while(|x| **x == ch).count()
}

fn find_backtick_close(c: &[char], from: usize, n: usize) -> Option<usize> {
    let mut j = from;
    while j < c.len() {
        if c[j] == '`' {
            let m = run(c, j, '`');
            if m == n {
                return Some(j);
            }
            j += m;
        } else {
            j += 1;
        }
    }
    None
}

/// `[label](url "title")` starting at the `[`: (label, url, index past `)`).
fn parse_link(c: &[char], open: usize) -> Option<(String, String, usize)> {
    let mut depth = 0;
    let mut j = open;
    let close = loop {
        match c.get(j)? {
            '\\' => j += 1,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    break j;
                }
            }
            _ => {}
        }
        j += 1;
    };
    if c.get(close + 1) != Some(&'(') {
        return None;
    }
    let mut depth = 0;
    let mut k = close + 1;
    let end = loop {
        match c.get(k)? {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    break k;
                }
            }
            _ => {}
        }
        k += 1;
    };
    let label: String = c[open + 1..close].iter().collect();
    let target: String = c[close + 2..end].iter().collect();
    let target = target.trim();
    let url = match target.find(" \"") {
        Some(p) if target.ends_with('"') => &target[..p],
        _ => target,
    };
    let url = url.trim_start_matches('<').trim_end_matches('>');
    Some((label, url.to_string(), end + 1))
}

/// Emphasis opening at `i`: (style, delimiter length, index of the closer).
fn emphasis(c: &[char], i: usize) -> Option<(Style, usize, usize)> {
    let ch = c[i];
    let n = run(c, i, ch);
    if ch == '~' && n != 2 || n > 3 {
        return None;
    }
    let next = *c.get(i + n)?;
    if next.is_whitespace() {
        return None;
    }
    let prev = i.checked_sub(1).map(|p| c[p]);
    if ch == '_' && prev.is_some_and(|p| p.is_alphanumeric()) {
        return None;
    }
    let mut j = i + n;
    while j < c.len() {
        match c[j] {
            '\\' => j += 2,
            '`' => {
                let m = run(c, j, '`');
                j = find_backtick_close(c, j + m, m).map_or(j + m, |e| e + m);
            }
            x if x == ch => {
                let m = run(c, j, ch);
                let after = c.get(j + m);
                let closes = m == n
                    && !c[j - 1].is_whitespace()
                    && !(ch == '_' && after.is_some_and(|a| a.is_alphanumeric()));
                if closes {
                    let style = match (ch, n) {
                        ('~', _) => Style::new().strikethrough(),
                        (_, 1) => Style::new().italic(),
                        (_, 2) => Style::new().bold(),
                        _ => Style::new().bold().italic(),
                    };
                    return Some((style, n, j));
                }
                j += m;
            }
            _ => j += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\u{1b}' {
                for n in it.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn has(rendered: &str, style: Style, text: &str) -> bool {
        rendered.contains(&format!("{style}{text}"))
    }

    #[test]
    fn headings_drop_markers_and_style_text() {
        let r = render("# Title\n## Sub ##\n#nope\nUnder\n===");
        assert_eq!(strip(&r), "Title\nSub\n#nope\nUnder");
        assert!(has(&r, heading(1), "Title"));
        assert!(has(&r, heading(2), "Sub"));
        assert!(has(&r, heading(1), "Under"));
    }

    #[test]
    fn inline_spans_are_styled_and_markers_removed() {
        let r = render("a **b** *c* _d_ ~~e~~ `f*g*` ***h***");
        assert_eq!(strip(&r), "a b c d e f*g* h");
        assert!(has(&r, Style::new().bold(), "b"));
        assert!(has(&r, Style::new().italic(), "c"));
        assert!(has(&r, Style::new().italic(), "d"));
        assert!(has(&r, Style::new().strikethrough(), "e"));
        assert!(has(&r, code(), "f*g*"));
        assert!(has(&r, Style::new().bold().italic(), "h"));
    }

    #[test]
    fn unmatched_and_intraword_delimiters_stay_literal() {
        let r = render("snake_case_name 2 * 3 * 4 **open `tick \\*lit\\*");
        assert_eq!(strip(&r), "snake_case_name 2 * 3 * 4 **open `tick *lit*");
    }

    #[test]
    fn links_images_and_autolinks() {
        let r = render("see [docs](https://x.dev \"t\") ![shot](a.png) <https://y.dev>");
        assert_eq!(
            strip(&r),
            "see docs (https://x.dev) [image: shot] a.png https://y.dev"
        );
        assert!(has(&r, link(), "docs"));
        assert!(has(&r, link(), "https://y.dev"));
        let r = render("[https://z.dev](https://z.dev)");
        assert_eq!(strip(&r), "https://z.dev");
    }

    #[test]
    fn fenced_code_is_verbatim_with_gutter() {
        let r = render("```rust\nlet x = **y**;\n```\nafter");
        assert_eq!(strip(&r), "│ let x = **y**;\nafter");
        assert!(has(&r, code(), "let x = **y**;"));
    }

    #[test]
    fn lists_tasks_quotes_rules() {
        let r = render("- a\n  * b\n1. c\n- [ ] d\n- [x] e\n> **q**\n> - r\n---");
        assert_eq!(
            strip(&r),
            "• a\n  • b\n1. c\n• ☐ d\n• ☑ e\n│ q\n│ • r\n────────────────────────────────────────"
        );
    }

    #[test]
    fn tables_are_laid_out_as_aligned_grids() {
        let r = render("| Name | Qty | Note |\n|:-----|----:|:----:|\n| apple | 3 | ok |\n| kiwi | 12 | **ripe** |");
        assert_eq!(
            strip(&r),
            "┌───────┬─────┬──────┐\n\
             │ Name  │ Qty │ Note │\n\
             ├───────┼─────┼──────┤\n\
             │ apple │   3 │  ok  │\n\
             │ kiwi  │  12 │ ripe │\n\
             └───────┴─────┴──────┘"
        );
        assert!(has(&r, Style::new().bold(), "Name"));
        assert!(has(&r, Style::new().bold(), "ripe"));
    }

    #[test]
    fn table_rows_without_outer_pipes_and_ragged_rows() {
        let r = render("a | b\n--|--\n1 |\n1 | 2 | 3\nafter");
        assert_eq!(
            strip(&r),
            "┌───┬───┐\n│ a │ b │\n├───┼───┤\n│ 1 │   │\n│ 1 │ 2 │\n└───┴───┘\nafter"
        );
    }

    #[test]
    fn escaped_pipes_stay_inside_cells() {
        let r = render("| op | `x` |\n|---|---|\n| or | `a \\|\\| b` |");
        assert_eq!(
            strip(&r),
            "┌────┬────────┐\n│ op │ x      │\n├────┼────────┤\n│ or │ a || b │\n└────┴────────┘"
        );
        assert!(has(&r, code(), "a || b"));
    }

    #[test]
    fn wide_characters_take_two_columns() {
        let r = render("| 名前 | x |\n|---|---|\n| 東京都 | 🍣 |");
        assert_eq!(
            strip(&r),
            "┌────────┬────┐\n│ 名前   │ x  │\n├────────┼────┤\n│ 東京都 │ 🍣 │\n└────────┴────┘"
        );
    }

    #[test]
    fn tables_end_at_blank_lines_and_work_in_quotes() {
        let r = render("> | a |\n> |---|\n> | 1 |\n\n| 2 |");
        assert_eq!(
            strip(&r),
            "│ ┌───┐\n│ │ a │\n│ ├───┤\n│ │ 1 │\n│ └───┘\n\n| 2 |"
        );
    }

    #[test]
    fn pipes_without_a_delimiter_row_are_plain_text() {
        let r = render("| a | b |\n| c | d |\nx | y\n|-|-|-|");
        assert_eq!(strip(&r), "| a | b |\n| c | d |\nx | y\n|-|-|-|");
        assert_eq!(split_row("a \\\\| b"), vec!["a \\\\", "b"]);
    }

    #[test]
    fn display_width_ignores_escapes() {
        let s = format!("{}ab{:#}", code(), code());
        assert_eq!(display_width(&s), 2);
        assert_eq!(display_width("e\u{301}"), 1);
        assert_eq!(display_width("ｱ漢"), 3);
    }

    #[test]
    fn nested_spans_restore_the_outer_style() {
        let r = render("# a `b` c");
        let after_code = format!("{}{}", heading(1), " c");
        assert!(r.contains(&after_code), "{r:?}");
    }

    #[test]
    fn plain_text_is_unchanged() {
        assert_eq!(strip(&render("just text\n\nmore")), "just text\n\nmore");
    }
}
