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
        if trimmed.starts_with('|') {
            if is_table_separator(trimmed) {
                let g = muted();
                out.push(format!("{g}{trimmed}{g:#}"));
            } else {
                let header = lines
                    .get(i + 1)
                    .is_some_and(|n| is_table_separator(n.trim()));
                out.push(table_row(trimmed, header));
            }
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

fn is_table_separator(t: &str) -> bool {
    t.starts_with('|') && t.contains('-') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn table_row(t: &str, header: bool) -> String {
    let g = muted();
    let base = if header {
        Style::new().bold()
    } else {
        Style::new()
    };
    let inner = t.trim_end();
    let inner = inner.strip_prefix('|').unwrap_or(inner);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut out = format!("{g}│{g:#}");
    for cell in inner.split('|') {
        let _ = write!(out, "{}{g}│{g:#}", inline(cell, base));
    }
    out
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
    fn lists_tasks_quotes_rules_tables() {
        let r = render("- a\n  * b\n1. c\n- [ ] d\n- [x] e\n> **q**\n> - r\n---\n| h | i |\n|---|---|\n| 1 | 2 |");
        assert_eq!(
            strip(&r),
            "• a\n  • b\n1. c\n• ☐ d\n• ☑ e\n│ q\n│ • r\n────────────────────────────────────────\n│ h │ i │\n|---|---|\n│ 1 │ 2 │"
        );
        assert!(has(&r, Style::new().bold(), " h "));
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
