//! Lightweight Markdown parser and `NSAttributedString` renderer for chat
//! bubbles in Settings › Plugins › Scripts.
//!
//! Pure block/inline parsing lives here with no AppKit dependency so it is
//! directly unit-tested; `attributed()` turns the parsed blocks into native
//! macOS rich text (headings, lists with hanging indents, quotes, fenced code
//! blocks, inline code, bold, italic, strikethrough, and safe http/https links).

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSBackgroundColorAttributeName, NSColor, NSFont, NSFontAttributeName, NSFontManager, NSFontTraitMask,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSLinkAttributeName,
    NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSStrikethroughStyleAttributeName, NSUnderlineStyle,
    NSUnderlineStyleAttributeName,
};
use objc2_foundation::{NSAttributedString, NSDictionary, NSMutableAttributedString, NSNumber, NSString, NSURL};

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading { level: u8, spans: Vec<Span> },
    Paragraph(Vec<Span>),
    Bullet { indent: u8, spans: Vec<Span> },
    Ordered { number: String, indent: u8, spans: Vec<Span> },
    Quote(Vec<Span>),
    CodeBlock { lang: String, code: String },
    Rule,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: Option<String>,
}

impl Span {
    fn same_style(&self, other: &Self) -> bool {
        self.bold == other.bold
            && self.italic == other.italic
            && self.code == other.code
            && self.strike == other.strike
            && self.link == other.link
    }
}

/// Parse Markdown text into structured blocks and inline spans.
pub fn parse(input: &str) -> Vec<Block> {
    let normalized = input.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut blocks: Vec<Block> = Vec::new();
    let mut para: Vec<&str> = Vec::new();

    let flush_para = |para: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if para.is_empty() {
            return;
        }
        let mut spans: Vec<Span> = Vec::new();
        for (idx, line) in para.iter().enumerate() {
            if idx > 0 {
                push_span(&mut spans, Span { text: "\n".to_string(), ..Span::default() });
            }
            for span in parse_inline(line) {
                push_span(&mut spans, span);
            }
        }
        if !spans.is_empty() {
            blocks.push(Block::Paragraph(spans));
        }
        para.clear();
    };

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        // Fenced code block.
        if let Some(after_ticks) = line.trim_start().strip_prefix("```") {
            flush_para(&mut para, &mut blocks);
            let lang = after_ticks.trim().to_string();
            i += 1;
            let mut body: Vec<&str> = Vec::new();
            while i < lines.len() {
                if lines[i].trim() == "```" {
                    i += 1;
                    break;
                }
                body.push(lines[i]);
                i += 1;
            }
            blocks.push(Block::CodeBlock { lang, code: body.join("\n") });
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para, &mut blocks);
            i += 1;
            continue;
        }

        if is_rule(trimmed) {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        if let Some((level, rest)) = heading(trimmed) {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Heading { level, spans: parse_inline(rest) });
            i += 1;
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix('>') {
            flush_para(&mut para, &mut blocks);
            let rest = rest.strip_prefix(' ').unwrap_or(rest);
            blocks.push(Block::Quote(parse_inline(rest)));
            i += 1;
            continue;
        }

        if let Some((indent, rest)) = bullet(line) {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Bullet { indent, spans: parse_inline(rest) });
            i += 1;
            continue;
        }

        if let Some((indent, number, rest)) = ordered(line) {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Ordered { number, indent, spans: parse_inline(rest) });
            i += 1;
            continue;
        }

        para.push(line);
        i += 1;
    }
    flush_para(&mut para, &mut blocks);
    blocks
}

fn is_rule(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    chars.len() >= 3 && matches!(chars[0], '-' | '*' | '_') && chars.iter().all(|c| *c == chars[0])
}

fn heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed[hashes..].strip_prefix(' ')?;
    let rest = rest.trim_end_matches('#').trim();
    (!rest.is_empty()).then_some((hashes.min(3) as u8, rest))
}

fn leading_indent(line: &str) -> (u8, &str) {
    let spaces = line.bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
    let indent = (spaces / 2).min(2) as u8;
    (indent, &line[spaces..])
}

fn bullet(line: &str) -> Option<(u8, &str)> {
    let (indent, rest) = leading_indent(line);
    let item = rest.strip_prefix("- ").or_else(|| rest.strip_prefix("* ")).or_else(|| rest.strip_prefix("+ "))?;
    Some((indent, item.trim()))
}

fn ordered(line: &str) -> Option<(u8, String, &str)> {
    let (indent, rest) = leading_indent(line);
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if !(1..=3).contains(&digits) {
        return None;
    }
    let after = &rest[digits..];
    let item = after.strip_prefix(". ").or_else(|| after.strip_prefix(") "))?;
    Some((indent, rest[..digits].to_string(), item.trim()))
}

fn push_span(out: &mut Vec<Span>, span: Span) {
    if span.text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.same_style(&span) {
            last.text.push_str(&span.text);
            return;
        }
    }
    out.push(span);
}

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    link: Option<String>,
}

fn parse_inline(text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    parse_inline_with(text, &Style::default(), &mut out);
    out
}

fn is_word_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

fn find_closing_delim(s: &str, delim: &str, check_word_boundary: bool) -> Option<usize> {
    let mut offset = 0;
    while let Some(pos) = s[offset..].find(delim) {
        let abs = offset + pos;
        let end = abs + delim.len();
        let before = s[..abs].chars().next_back();
        let after = s[end..].chars().next();
        let non_empty = abs > 0 && !before.is_some_and(char::is_whitespace);
        let boundary_ok = !check_word_boundary || !is_word_char(after);
        if non_empty && boundary_ok {
            return Some(abs);
        }
        offset = abs + 1;
    }
    None
}

fn parse_inline_with(text: &str, style: &Style, out: &mut Vec<Span>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];

        // Backslash escape for ASCII punctuation.
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            push_span(
                out,
                Span {
                    text: text[i + 1..i + 2].to_string(),
                    bold: style.bold,
                    italic: style.italic,
                    code: false,
                    strike: style.strike,
                    link: style.link.clone(),
                },
            );
            i += 2;
            continue;
        }

        // Inline code: ``...`` or `...`.
        if bytes[i] == b'`' {
            let ticks = rest.bytes().take_while(|b| *b == b'`').count();
            let delim = &rest[..ticks];
            if let Some(end) = rest[ticks..].find(delim) {
                let inner = &rest[ticks..ticks + end];
                let code_text = if ticks > 1 { inner.trim() } else { inner };
                if !code_text.is_empty() {
                    push_span(
                        out,
                        Span {
                            text: code_text.to_string(),
                            bold: style.bold,
                            italic: style.italic,
                            code: true,
                            strike: style.strike,
                            link: style.link.clone(),
                        },
                    );
                    i += ticks + end + ticks;
                    continue;
                }
            }
        }

        // Link: [label](https://...)
        if bytes[i] == b'[' && style.link.is_none() {
            if let Some(close_bracket) = rest[1..].find(']') {
                let after_bracket = &rest[1 + close_bracket + 1..];
                if let Some(after_paren) = after_bracket.strip_prefix('(') {
                    if let Some(close_paren) = after_paren.find(')') {
                        let label = &rest[1..1 + close_bracket];
                        let url = after_paren[..close_paren].trim();
                        if !label.is_empty() && !label.contains('[') && (url.starts_with("https://") || url.starts_with("http://")) {
                            let mut linked = style.clone();
                            linked.link = Some(url.to_string());
                            parse_inline_with(label, &linked, out);
                            i += 1 + close_bracket + 1 + 1 + close_paren + 1;
                            continue;
                        }
                    }
                }
            }
        }

        // Bold + italic: ***...***
        if rest.starts_with("***") && !rest[3..].starts_with(char::is_whitespace) {
            if let Some(end) = find_closing_delim(&rest[3..], "***", false) {
                let mut next = style.clone();
                next.bold = true;
                next.italic = true;
                parse_inline_with(&rest[3..3 + end], &next, out);
                i += 3 + end + 3;
                continue;
            }
        }

        // Bold: **...** or __...__
        if rest.starts_with("**") && !rest[2..].starts_with(char::is_whitespace) {
            if let Some(end) = find_closing_delim(&rest[2..], "**", false) {
                let mut next = style.clone();
                next.bold = true;
                parse_inline_with(&rest[2..2 + end], &next, out);
                i += 2 + end + 2;
                continue;
            }
        }
        if rest.starts_with("__") && !is_word_char(text[..i].chars().next_back()) && !rest[2..].starts_with(char::is_whitespace) {
            if let Some(end) = find_closing_delim(&rest[2..], "__", true) {
                let mut next = style.clone();
                next.bold = true;
                parse_inline_with(&rest[2..2 + end], &next, out);
                i += 2 + end + 2;
                continue;
            }
        }

        // Strikethrough: ~~...~~
        if rest.starts_with("~~") && !rest[2..].starts_with(char::is_whitespace) {
            if let Some(end) = find_closing_delim(&rest[2..], "~~", false) {
                let mut next = style.clone();
                next.strike = true;
                parse_inline_with(&rest[2..2 + end], &next, out);
                i += 2 + end + 2;
                continue;
            }
        }

        // Italic: *...* or _..._ (word-boundary checked for `_` so snake_case stays plain).
        if bytes[i] == b'*' && !rest.starts_with("**") && !rest[1..].starts_with(char::is_whitespace) {
            if let Some(end) = find_closing_delim(&rest[1..], "*", false) {
                let mut next = style.clone();
                next.italic = true;
                parse_inline_with(&rest[1..1 + end], &next, out);
                i += 1 + end + 1;
                continue;
            }
        }
        if bytes[i] == b'_' && !rest.starts_with("__") && !is_word_char(text[..i].chars().next_back()) && !rest[1..].starts_with(char::is_whitespace) {
            if let Some(end) = find_closing_delim(&rest[1..], "_", true) {
                let mut next = style.clone();
                next.italic = true;
                parse_inline_with(&rest[1..1 + end], &next, out);
                i += 1 + end + 1;
                continue;
            }
        }

        // Plain character.
        let ch = rest.chars().next().unwrap();
        push_span(
            out,
            Span {
                text: ch.to_string(),
                bold: style.bold,
                italic: style.italic,
                code: false,
                strike: style.strike,
                link: style.link.clone(),
            },
        );
        i += ch.len_utf8();
    }
}

// ---------------------------------------------------------------- AppKit rendering

fn make_font(size: f64, bold: bool, italic: bool, code: bool, mtm: MainThreadMarker) -> Retained<NSFont> {
    if code {
        let weight = unsafe { if bold { NSFontWeightSemibold } else { NSFontWeightRegular } };
        return NSFont::monospacedSystemFontOfSize_weight((size - 0.5).max(9.0), weight);
    }
    let base = if bold {
        NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightSemibold })
    } else {
        NSFont::systemFontOfSize(size)
    };
    if italic {
        NSFontManager::sharedFontManager(mtm).convertFont_toHaveTrait(&base, NSFontTraitMask::ItalicFontMask)
    } else {
        base
    }
}

fn paragraph_style(first_indent: f64, head_indent: f64, line_spacing: f64, space_before: f64, space_after: f64) -> Retained<NSMutableParagraphStyle> {
    let style = NSMutableParagraphStyle::new();
    style.setFirstLineHeadIndent(first_indent);
    style.setHeadIndent(head_indent);
    style.setLineSpacing(line_spacing);
    style.setParagraphSpacingBefore(space_before);
    style.setParagraphSpacing(space_after);
    style
}

fn append_run(
    out: &NSMutableAttributedString,
    text: &str,
    font: &NSFont,
    fg: &NSColor,
    bg: Option<&NSColor>,
    para: &NSMutableParagraphStyle,
    strike: bool,
    link: Option<&str>,
) {
    if text.is_empty() {
        return;
    }
    let strike_num = strike.then(|| NSNumber::new_isize(NSUnderlineStyle::Single.0));
    let link_url = link.and_then(|u| NSURL::URLWithString(&NSString::from_str(u)));
    let underline_num = link_url.as_ref().map(|_| NSNumber::new_isize(NSUnderlineStyle::Single.0));

    let mut keys: Vec<&NSString> = Vec::with_capacity(6);
    let mut vals: Vec<&AnyObject> = Vec::with_capacity(6);
    unsafe {
        keys.push(NSFontAttributeName);
        vals.push(font);
        keys.push(NSForegroundColorAttributeName);
        vals.push(fg);
        keys.push(NSParagraphStyleAttributeName);
        vals.push(para);
        if let Some(bg) = bg {
            keys.push(NSBackgroundColorAttributeName);
            vals.push(bg);
        }
        if let Some(n) = &strike_num {
            keys.push(NSStrikethroughStyleAttributeName);
            vals.push(n);
        }
        if let (Some(url), Some(n)) = (&link_url, &underline_num) {
            keys.push(NSLinkAttributeName);
            vals.push(url);
            keys.push(NSUnderlineStyleAttributeName);
            vals.push(n);
        }
    }
    let attrs = NSDictionary::from_slices(&keys, &vals);
    let piece = unsafe { NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &NSString::from_str(text), Some(&attrs)) };
    out.appendAttributedString(&piece);
}

/// Render Markdown into an `NSAttributedString` suitable for a chat bubble.
/// `on_accent` styles text for the user's accent-coloured bubble (white text).
pub fn attributed(input: &str, size: f64, on_accent: bool, mtm: MainThreadMarker) -> Retained<NSAttributedString> {
    let blocks = parse(input);
    let out = NSMutableAttributedString::new();
    let fg = if on_accent { NSColor::whiteColor() } else { NSColor::labelColor() };
    let muted = if on_accent { NSColor::whiteColor().colorWithAlphaComponent(0.78) } else { NSColor::secondaryLabelColor() };
    let code_bg = if on_accent { NSColor::whiteColor().colorWithAlphaComponent(0.18) } else { NSColor::labelColor().colorWithAlphaComponent(0.08) };
    let link_fg = if on_accent { NSColor::whiteColor() } else { NSColor::linkColor() };

    let total = blocks.len();
    for (idx, block) in blocks.iter().enumerate() {
        let is_first = idx == 0;
        let is_last = idx + 1 == total;
        let next_is_list = matches!(blocks.get(idx + 1), Some(Block::Bullet { .. } | Block::Ordered { .. }));

        if !is_first {
            // Paragraph separator inherits the previous block's trailing spacing.
            let nl = NSAttributedString::initWithString(NSAttributedString::alloc(), &NSString::from_str("\n"));
            out.appendAttributedString(&nl);
        }

        let append_spans = |spans: &[Span], base_size: f64, force_bold: bool, base_fg: &NSColor, para: &NSMutableParagraphStyle| {
            for span in spans {
                let font = make_font(base_size, force_bold || span.bold, span.italic, span.code, mtm);
                let color = if span.link.is_some() { &link_fg } else { base_fg };
                let bg = span.code.then_some(&*code_bg);
                append_run(&out, &span.text, &font, color, bg, para, span.strike, span.link.as_deref());
            }
        };

        match block {
            Block::Heading { level, spans } => {
                let h_size = match level {
                    1 => size + 2.0,
                    2 => size + 1.0,
                    _ => size + 0.5,
                };
                let before = if is_first { 0.0 } else { 4.0 };
                let after = if is_last { 0.0 } else { 3.0 };
                let para = paragraph_style(0.0, 0.0, 2.0, before, after);
                append_spans(spans, h_size, true, &fg, &para);
            }
            Block::Paragraph(spans) => {
                let after = if is_last { 0.0 } else { 6.0 };
                let para = paragraph_style(0.0, 0.0, 2.0, 0.0, after);
                append_spans(spans, size, false, &fg, &para);
            }
            Block::Bullet { indent, spans } => {
                let base = *indent as f64 * 10.0;
                let after = if is_last { 0.0 } else if next_is_list { 2.0 } else { 6.0 };
                let para = paragraph_style(base, base + 12.0, 2.0, 0.0, after);
                let marker = if *indent == 0 { "• " } else { "◦ " };
                let font = make_font(size, false, false, false, mtm);
                append_run(&out, marker, &font, &muted, None, &para, false, None);
                append_spans(spans, size, false, &fg, &para);
            }
            Block::Ordered { number, indent, spans } => {
                let base = *indent as f64 * 10.0;
                let after = if is_last { 0.0 } else if next_is_list { 2.0 } else { 6.0 };
                let para = paragraph_style(base, base + 17.0, 2.0, 0.0, after);
                let marker = format!("{number}. ");
                let font = make_font(size, false, false, false, mtm);
                append_run(&out, &marker, &font, &muted, None, &para, false, None);
                append_spans(spans, size, false, &fg, &para);
            }
            Block::Quote(spans) => {
                let after = if is_last { 0.0 } else { 5.0 };
                let para = paragraph_style(4.0, 14.0, 2.0, 0.0, after);
                let font = make_font(size, false, false, false, mtm);
                append_run(&out, "▎ ", &font, &muted, None, &para, false, None);
                append_spans(spans, size, false, &muted, &para);
            }
            Block::CodeBlock { lang, code } => {
                let after = if is_last { 0.0 } else { 6.0 };
                let para = paragraph_style(4.0, 4.0, 1.5, 2.0, after);
                if !lang.is_empty() {
                    let lang_font = make_font(size - 2.0, true, false, true, mtm);
                    append_run(&out, &format!("{lang}\n"), &lang_font, &muted, Some(&code_bg), &para, false, None);
                }
                let code_font = make_font(size - 0.5, false, false, true, mtm);
                append_run(&out, code, &code_font, &fg, Some(&code_bg), &para, false, None);
            }
            Block::Rule => {
                let after = if is_last { 0.0 } else { 4.0 };
                let para = paragraph_style(0.0, 0.0, 1.0, 2.0, after);
                let font = make_font(size - 1.0, false, false, false, mtm);
                append_run(&out, "────────────", &font, &muted, None, &para, false, None);
            }
        }
    }

    Retained::into_super(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_lists_quotes_rules_and_code_blocks() {
        let md = "## Review\n\n- Controls **Finder** and `Safari`\n  - Nested *item*\n1. First\n2. Second\n\n> Safe to run\n\n```sh\nsecurity add-generic-password -s foo -w bar\n```\n\n---\nDone.";
        let blocks = parse(md);
        assert!(matches!(&blocks[0], Block::Heading { level: 2, spans } if spans[0].text == "Review"));
        assert!(matches!(&blocks[1], Block::Bullet { indent: 0, spans } if spans.iter().any(|s| s.bold && s.text == "Finder") && spans.iter().any(|s| s.code && s.text == "Safari")));
        assert!(matches!(&blocks[2], Block::Bullet { indent: 1, spans } if spans.iter().any(|s| s.italic && s.text == "item")));
        assert!(matches!(&blocks[3], Block::Ordered { number, .. } if number == "1"));
        assert!(matches!(&blocks[4], Block::Ordered { number, .. } if number == "2"));
        assert!(matches!(&blocks[5], Block::Quote(spans) if spans[0].text == "Safe to run"));
        assert!(matches!(&blocks[6], Block::CodeBlock { lang, code } if lang == "sh" && code.contains("security add-generic-password")));
        assert_eq!(blocks[7], Block::Rule);
        assert!(matches!(&blocks[8], Block::Paragraph(spans) if spans[0].text == "Done."));
    }

    #[test]
    fn inline_markdown_handles_formatting_links_escapes_and_snake_case() {
        let spans = parse_inline("Use `foo_bar` and my_var_name with **bold**, *ital*, ***both***, ~~old~~, and [docs](https://example.com).");
        assert!(spans.iter().any(|s| s.code && s.text == "foo_bar"));
        // snake_case must NOT become italic.
        assert!(spans.iter().any(|s| !s.italic && s.text.contains("my_var_name")));
        assert!(spans.iter().any(|s| s.bold && !s.italic && s.text == "bold"));
        assert!(spans.iter().any(|s| s.italic && !s.bold && s.text == "ital"));
        assert!(spans.iter().any(|s| s.bold && s.italic && s.text == "both"));
        assert!(spans.iter().any(|s| s.strike && s.text == "old"));
        assert!(spans.iter().any(|s| s.link.as_deref() == Some("https://example.com") && s.text == "docs"));

        // Non-http(s) links are NOT turned into clickable links.
        let unsafe_link = parse_inline("[click](file:///etc/passwd)");
        assert!(unsafe_link.iter().all(|s| s.link.is_none()));

        // Unclosed markers degrade gracefully to literal text without hanging.
        let unclosed = parse_inline("a **bold and `code and _under");
        assert_eq!(unclosed.iter().map(|s| s.text.as_str()).collect::<String>(), "a **bold and `code and _under");

        // Escaped asterisks stay literal.
        let escaped = parse_inline(r"\*not italic\*");
        assert_eq!(escaped.len(), 1);
        assert!(!escaped[0].italic);
        assert_eq!(escaped[0].text, "*not italic*");
    }

    #[test]
    fn preserves_single_newlines_inside_plain_paragraphs() {
        let blocks = parse("Line one\nLine two\n\nSecond paragraph");
        assert_eq!(blocks.len(), 2);
        let Block::Paragraph(first) = &blocks[0] else { panic!() };
        assert_eq!(first[0].text, "Line one\nLine two");
    }
}
