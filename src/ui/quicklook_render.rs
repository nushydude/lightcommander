use crate::ui::theme::{Palette, ThemeKind};
use windows::Win32::Foundation::COLORREF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFormatKind {
    Plain,
    Markdown,
    Json,
    Xml,
    Html,
}

pub fn classify_text_format(ext_clean: &str) -> TextFormatKind {
    match ext_clean {
        "md" | "markdown" | "mdown" | "mkd" => TextFormatKind::Markdown,
        "json" | "jsonc" => TextFormatKind::Json,
        "xml" | "svg" | "xaml" | "csproj" | "vcxproj" | "plist" | "rss" | "atom" | "config"
        | "manifest" | "resx" => TextFormatKind::Xml,
        "html" | "htm" | "xhtml" => TextFormatKind::Html,
        _ => TextFormatKind::Plain,
    }
}

pub fn is_pdf_ext(ext_clean: &str) -> bool {
    ext_clean == "pdf"
}

pub fn is_video_ext(ext_clean: &str) -> bool {
    matches!(
        ext_clean,
        "mp4"
            | "m4v"
            | "mov"
            | "wmv"
            | "avi"
            | "mkv"
            | "webm"
            | "mpg"
            | "mpeg"
            | "ts"
            | "m2ts"
            | "asf"
            | "3gp"
    )
}

pub fn format_duration_mmss(total_secs: u64) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

const CF_TEXT: usize = 1;
const CF_MUTED: usize = 2;
const CF_KEY: usize = 3;
const CF_STRING: usize = 4;
const CF_NUMBER: usize = 5;
const CF_KEYWORD: usize = 6;

fn rtf_color_entry(c: COLORREF) -> String {
    let r = c.0 & 0xFF;
    let g = (c.0 >> 8) & 0xFF;
    let b = (c.0 >> 16) & 0xFF;
    format!(r"\red{r}\green{g}\blue{b};")
}

fn rtf_header(palette: &Palette, default_font: usize, base_half_pt: i32) -> String {
    let (key_c, str_c, num_c, kw_c) = match palette.kind {
        ThemeKind::Dark => (
            0x00F0B878u32, // RGB(0x78, 0xB8, 0xF0) packed BGR -> use manual RGB below
            0u32,
            0u32,
            0u32,
        ),
        _ => (0, 0, 0, 0),
    };
    let _ = (key_c, str_c, num_c, kw_c);
    let (c_key, c_str, c_num, c_kw) = match palette.kind {
        ThemeKind::Dark => (
            COLORREF(0xF0B878), // sky blue
            COLORREF(0x8CD098), // soft green
            COLORREF(0x78B8EE), // warm amber
            COLORREF(0xE89EC4), // lavender
        ),
        ThemeKind::HighContrast => (
            palette.warm_accent,
            palette.focus,
            palette.warm_accent,
            palette.secondary,
        ),
        ThemeKind::Light => (
            COLORREF(0x9A4E1A), // deep blue
            COLORREF(0x3E702B), // forest green
            COLORREF(0x185AA6), // burnt orange
            COLORREF(0x8C326E), // plum
        ),
    };

    let mut hdr = String::with_capacity(512);
    hdr.push_str(r"{\rtf1\ansi\ansicpg65001\deff");
    hdr.push_str(&default_font.to_string());
    hdr.push_str(r"{\fonttbl{\f0\fswiss Segoe UI;}{\f1\fmodern Consolas;}}");
    hdr.push_str(r"{\colortbl;");
    hdr.push_str(&rtf_color_entry(palette.text));
    hdr.push_str(&rtf_color_entry(palette.secondary));
    hdr.push_str(&rtf_color_entry(c_key));
    hdr.push_str(&rtf_color_entry(c_str));
    hdr.push_str(&rtf_color_entry(c_num));
    hdr.push_str(&rtf_color_entry(c_kw));
    hdr.push('}');
    hdr.push_str(&format!(
        r"\viewkind4\uc1\pard\cf1\f{default_font}\fs{base_half_pt} "
    ));
    hdr
}

fn push_rtf_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '{' => out.push_str(r"\{"),
            '}' => out.push_str(r"\}"),
            '\r' => {}
            '\n' => out.push_str(r"\line "),
            '\t' => out.push_str(r"\tab "),
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for &u in c.encode_utf16(&mut buf).iter() {
                    let signed = u as i16;
                    out.push_str(&format!(r"\u{signed}?"));
                }
            }
        }
    }
}

fn push_colored(out: &mut String, color_idx: usize, text: &str) {
    out.push_str(&format!(r"\cf{color_idx} "));
    push_rtf_escaped(out, text);
}

pub fn render_text_to_rtf(
    kind: TextFormatKind,
    raw: &str,
    palette: &Palette,
    base_pt: i32,
) -> String {
    let pt = base_pt.clamp(8, 28);
    let base_half_pt = pt * 2;
    let default_font = match kind {
        TextFormatKind::Markdown | TextFormatKind::Html => 0,
        TextFormatKind::Json | TextFormatKind::Xml | TextFormatKind::Plain => 1,
    };
    let mut out = rtf_header(palette, default_font, base_half_pt);
    match kind {
        TextFormatKind::Markdown => render_markdown_body(&mut out, raw, pt),
        TextFormatKind::Json => render_json_body(&mut out, raw),
        TextFormatKind::Xml => render_xml_body(&mut out, raw),
        TextFormatKind::Html => render_html_body(&mut out, raw, pt),
        TextFormatKind::Plain => push_rtf_escaped(&mut out, raw),
    }
    out.push('}');
    out
}

fn render_markdown_body(out: &mut String, raw: &str, base_pt: i32) {
    let mut in_code_block = false;
    let normalized = raw.replace("\r\n", "\n");
    for (idx, line) in normalized.split('\n').enumerate() {
        if idx > 0 {
            out.push_str(r"\par ");
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            let lang = trimmed.trim_start_matches('`').trim();
            if in_code_block && !lang.is_empty() {
                out.push_str(&format!(r"\cf{CF_MUTED}\fs{} ", (base_pt - 1).max(7) * 2));
                push_rtf_escaped(out, &format!("[{lang}]"));
            }
            continue;
        }
        if in_code_block {
            out.push_str(&format!(
                r"\f1\li240\cf{CF_NUMBER}\fs{} ",
                (base_pt * 2 - 1).max(14)
            ));
            push_rtf_escaped(out, line);
            out.push_str(&format!(r"\f0\li0\fs{} ", base_pt * 2));
            continue;
        }

        if let Some(level) = count_md_heading(trimmed) {
            let title = trimmed[level..].trim_start();
            let scale = match level {
                1 => base_pt + 6,
                2 => base_pt + 4,
                3 => base_pt + 2,
                _ => base_pt + 1,
            };
            out.push_str(&format!(r"\sb100\sa40\b\cf{CF_KEY}\fs{} ", scale * 2));
            render_markdown_inline(out, title, base_pt);
            out.push_str(&format!(r"\b0\cf{CF_TEXT}\fs{}\sb0\sa0 ", base_pt * 2));
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            out.push_str(&format!(r"\cf{CF_MUTED} "));
            push_rtf_escaped(out, "────────────────────────────────────────");
            continue;
        }

        if let Some(quote) = trimmed.strip_prefix("> ") {
            out.push_str(&format!(r"\li240\cf{CF_MUTED}\i "));
            push_rtf_escaped(out, "│ ");
            render_markdown_inline(out, quote, base_pt);
            out.push_str(r"\i0\li0 ");
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            out.push_str(&format!(r"\li240\cf{CF_KEY} • \cf{CF_TEXT} "));
            render_markdown_inline(out, rest, base_pt);
            out.push_str(r"\li0 ");
            continue;
        }

        if let Some((num_prefix, rest)) = split_ordered_list(trimmed) {
            out.push_str(&format!(r"\li240\cf{CF_KEY} "));
            push_rtf_escaped(out, num_prefix);
            out.push_str(&format!(r"\cf{CF_TEXT} "));
            render_markdown_inline(out, rest, base_pt);
            out.push_str(r"\li0 ");
            continue;
        }

        out.push_str(&format!(r"\cf{CF_TEXT}\fs{} ", base_pt * 2));
        render_markdown_inline(out, line, base_pt);
    }
}

fn count_md_heading(line: &str) -> Option<usize> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
        Some(hashes)
    } else {
        None
    }
}

fn split_ordered_list(line: &str) -> Option<(&str, &str)> {
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && line[digits..].starts_with(". ") {
        Some((&line[..digits + 2], &line[digits + 2..]))
    } else {
        None
    }
}

fn render_markdown_inline(out: &mut String, mut s: &str, _base_pt: i32) {
    while !s.is_empty() {
        if let Some(rest) = s.strip_prefix('`')
            && let Some(end) = rest.find('`')
        {
            let code = &rest[..end];
            out.push_str(&format!(r"{{\f1\cf{CF_NUMBER} "));
            push_rtf_escaped(out, code);
            out.push('}');
            s = &rest[end + 1..];
            continue;
        }
        if let Some(rest) = s.strip_prefix("**")
            && let Some(end) = rest.find("**")
        {
            let bold = &rest[..end];
            out.push_str(r"{\b ");
            push_rtf_escaped(out, bold);
            out.push('}');
            s = &rest[end + 2..];
            continue;
        }
        if let Some(rest) = s.strip_prefix('*')
            && !rest.starts_with('*')
            && let Some(end) = rest.find('*')
        {
            let ital = &rest[..end];
            out.push_str(r"{\i ");
            push_rtf_escaped(out, ital);
            out.push('}');
            s = &rest[end + 1..];
            continue;
        }
        if let Some(rest) = s.strip_prefix('[')
            && let Some(mid) = rest.find("](")
            && let Some(end) = rest[mid + 2..].find(')')
        {
            let label = &rest[..mid];
            let url = &rest[mid + 2..mid + 2 + end];
            out.push_str(&format!(r"{{\ul\cf{CF_KEYWORD} "));
            push_rtf_escaped(out, label);
            out.push('}');
            if !url.is_empty() {
                out.push_str(&format!(r"{{\cf{CF_MUTED} ("));
                push_rtf_escaped(out, url);
                out.push_str(")}");
            }
            s = &rest[mid + 2 + end + 1..];
            continue;
        }
        let next_special = s
            .char_indices()
            .skip(1)
            .find(|&(_, ch)| matches!(ch, '`' | '*' | '['))
            .map(|(idx, _)| idx)
            .unwrap_or(s.len());
        push_rtf_escaped(out, &s[..next_special]);
        s = &s[next_special..];
    }
}

fn render_json_body(out: &mut String, raw: &str) {
    let raw = raw.trim_start_matches('\u{FEFF}');
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut indent = 0usize;

    let skip_ws = |idx: usize| -> usize {
        let mut j = idx;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        j
    };

    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // JSONC single-line comment
        if ch == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            push_colored(out, CF_MUTED, &raw[start..i]);
            if skip_ws(i) < bytes.len() {
                out.push_str(r"\par ");
                push_spaces(out, indent * 2);
            }
            continue;
        }
        // JSONC block comment
        if ch == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < bytes.len() {
                i + 2
            } else {
                bytes.len()
            };
            push_colored(out, CF_MUTED, &raw[start..i]);
            let next = skip_ws(i);
            if next < bytes.len() && !matches!(bytes[next], b',' | b'}' | b']') {
                out.push_str(r"\par ");
                push_spaces(out, indent * 2);
            }
            continue;
        }
        if ch == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            let slice = &raw[start..i];
            let next = skip_ws(i);
            let color = if bytes.get(next) == Some(&b':') {
                CF_KEY
            } else {
                CF_STRING
            };
            push_colored(out, color, slice);
            continue;
        }
        if ch == b'{' || ch == b'[' {
            let closing = if ch == b'{' { b'}' } else { b']' };
            let next = skip_ws(i + 1);
            if bytes.get(next) == Some(&closing) {
                push_colored(out, CF_MUTED, if ch == b'{' { "{}" } else { "[]" });
                i = next + 1;
            } else {
                push_colored(out, CF_MUTED, &raw[i..i + 1]);
                indent = (indent + 1).min(24);
                i += 1;
                if skip_ws(i) < bytes.len() {
                    out.push_str(r"\par ");
                    push_spaces(out, indent * 2);
                }
            }
            continue;
        }
        if ch == b'}' || ch == b']' {
            indent = indent.saturating_sub(1);
            out.push_str(r"\par ");
            push_spaces(out, indent * 2);
            push_colored(out, CF_MUTED, &raw[i..i + 1]);
            i += 1;
            continue;
        }
        if ch == b',' {
            push_colored(out, CF_MUTED, ",");
            i += 1;
            let next = skip_ws(i);
            if next < bytes.len() && !matches!(bytes[next], b'}' | b']') {
                out.push_str(r"\par ");
                push_spaces(out, indent * 2);
            }
            continue;
        }
        if ch == b':' {
            push_colored(out, CF_MUTED, ": ");
            i += 1;
            continue;
        }
        if ch == b'-' || ch.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                i += 1;
            }
            push_colored(out, CF_NUMBER, &raw[start..i]);
            continue;
        }
        if ch.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let word = &raw[start..i];
            let color = if matches!(word, "true" | "false" | "null") {
                CF_KEYWORD
            } else {
                CF_TEXT
            };
            push_colored(out, color, word);
            continue;
        }
        let next = raw[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        push_colored(out, CF_TEXT, &raw[i..i + next]);
        i += next;
    }
}

fn push_spaces(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
    }
}

fn xml_space_override(tag_inner: &str) -> Option<bool> {
    if let Some(val) = extract_tag_attr(tag_inner, "xml:space") {
        if val.eq_ignore_ascii_case("preserve") {
            return Some(true);
        }
        if val.eq_ignore_ascii_case("default") {
            return Some(false);
        }
    }
    None
}

fn render_xml_body(out: &mut String, raw: &str) {
    let mut rest = raw.trim_start_matches('\u{FEFF}');
    let mut indent = 0usize;
    let mut first_line = true;
    let mut preserve_stack: Vec<bool> = Vec::new();
    let mut mixed_depth: Option<usize> = None;

    let emit_newline = |o: &mut String, ind: usize, first: &mut bool| {
        if !*first {
            o.push_str(r"\par ");
        }
        *first = false;
        push_spaces(o, ind * 2);
    };

    while !rest.is_empty() {
        let preserve_space = preserve_stack.last().copied().unwrap_or(false);
        let in_mixed = mixed_depth.is_some();

        if rest.starts_with("<!--") {
            let end = rest.find("-->").map(|i| i + 3).unwrap_or(rest.len());
            if !in_mixed && !preserve_space {
                emit_newline(out, indent, &mut first_line);
            } else {
                first_line = false;
            }
            push_colored(out, CF_MUTED, &rest[..end]);
            rest = &rest[end..];
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>").map(|i| i + 3).unwrap_or(rest.len());
            if !in_mixed && !preserve_space && !rest[end..].starts_with("</") {
                emit_newline(out, indent, &mut first_line);
            } else {
                first_line = false;
            }
            push_colored(out, CF_STRING, &rest[..end]);
            rest = &rest[end..];
            continue;
        }
        if rest.starts_with('<') {
            if let Some(gt) = find_tag_end(rest) {
                let tag = &rest[..=gt];
                let inner = tag[1..tag.len() - 1].trim();
                let is_closing = inner.starts_with('/');
                let is_pi_or_decl = inner.starts_with('?') || inner.starts_with('!');
                let is_self_closing = inner.ends_with('/');
                if is_closing {
                    indent = indent.saturating_sub(1);
                    let stayed_inline = preserve_space || mixed_depth.is_some_and(|d| indent >= d);
                    if !stayed_inline {
                        emit_newline(out, indent, &mut first_line);
                    } else {
                        first_line = false;
                    }
                    write_colored_xml_tag(out, tag);
                    preserve_stack.pop();
                    if mixed_depth.is_some_and(|d| indent <= d) {
                        mixed_depth = None;
                    }
                } else {
                    if !in_mixed && !preserve_space {
                        emit_newline(out, indent, &mut first_line);
                    } else {
                        first_line = false;
                    }
                    write_colored_xml_tag(out, tag);
                    if !is_pi_or_decl && !is_self_closing {
                        let next_preserve = xml_space_override(inner).unwrap_or(preserve_space);
                        preserve_stack.push(next_preserve);
                        indent = (indent + 1).min(24);
                    }
                }
                rest = &rest[gt + 1..];
                continue;
            }
            let trimmed = if preserve_space { rest } else { rest.trim() };
            if !trimmed.is_empty() {
                if !in_mixed && !preserve_space {
                    emit_newline(out, indent, &mut first_line);
                }
                push_colored(out, CF_TEXT, trimmed);
            }
            break;
        }
        let next_lt = rest.find('<').unwrap_or(rest.len());
        let text = &rest[..next_lt];
        if preserve_space {
            if !text.is_empty() {
                first_line = false;
                push_colored(out, CF_TEXT, text);
            }
        } else {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                let next_is_close = rest[next_lt..].starts_with("</");
                let inline_candidate = in_mixed || !text.contains('\n');
                if inline_candidate {
                    if mixed_depth.is_none() && indent > 0 {
                        mixed_depth = Some(indent - 1);
                    }
                    first_line = false;
                    let emit = if next_is_close && !in_mixed {
                        trimmed
                    } else {
                        text
                    };
                    push_colored(out, CF_TEXT, emit);
                } else {
                    emit_newline(out, indent, &mut first_line);
                    push_colored(out, CF_TEXT, trimmed);
                }
            } else if in_mixed && !text.is_empty() && !text.contains('\n') {
                // Preserve inter-element whitespace inside mixed content (e.g. `<b>a</b> <i>b</i>`).
                push_colored(out, CF_TEXT, text);
            }
        }
        rest = &rest[next_lt..];
    }
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in s.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn write_colored_xml_tag(out: &mut String, tag: &str) {
    let bytes = tag.as_bytes();
    let mut i = 0usize;
    // Opening '<', '</', '<?', '<!'
    let prefix_len = if tag.starts_with("</") || tag.starts_with("<?") || tag.starts_with("<!") {
        2.min(tag.len())
    } else {
        1.min(tag.len())
    };
    push_colored(out, CF_MUTED, &tag[..prefix_len]);
    i += prefix_len;

    // Tag name
    let name_start = i;
    while i < bytes.len()
        && !bytes[i].is_ascii_whitespace()
        && !matches!(bytes[i], b'>' | b'/' | b'?')
    {
        i += 1;
    }
    if i > name_start {
        push_colored(out, CF_KEY, &tag[name_start..i]);
    }

    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_whitespace() {
            let ws_start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_colored(out, CF_TEXT, &tag[ws_start..i]);
        } else if ch == b'"' || ch == b'\'' {
            let q = ch;
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            push_colored(out, CF_STRING, &tag[start..i]);
        } else if matches!(ch, b'=' | b'/' | b'?' | b'>') {
            push_colored(out, CF_MUTED, &tag[i..i + 1]);
            i += 1;
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'=' | b'"' | b'\'' | b'/' | b'?' | b'>')
            {
                i += 1;
            }
            push_colored(out, CF_NUMBER, &tag[start..i]);
        }
    }
}

fn extract_tag_attr(tag_inner: &str, attr_name: &str) -> Option<String> {
    let bytes = tag_inner.as_bytes();
    let mut i = 0usize;
    // Skip tag name
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'/' | b'>')
        {
            i += 1;
        }
        let found_name = &tag_inner[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let v_start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            let slice = &tag_inner[v_start..i];
            if i < bytes.len() {
                i += 1;
            }
            slice
        } else {
            let v_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                i += 1;
            }
            &tag_inner[v_start..i]
        };
        if found_name.eq_ignore_ascii_case(attr_name) {
            return Some(decode_html_entities(val));
        }
    }
    None
}

enum HtmlListKind {
    Unordered,
    Ordered(usize),
}

fn render_html_body(out: &mut String, raw: &str, base_pt: i32) {
    let mut rest = raw;
    let mut skip_until: Option<&'static str> = None;
    let mut bold = 0u32;
    let mut italic = 0u32;
    let mut code = 0u32;
    let mut last_was_space = true;
    let mut has_output = false;
    let mut list_stack: Vec<HtmlListKind> = Vec::new();
    let mut row_cell_count = 0usize;

    while !rest.is_empty() {
        if let Some(close_tag) = skip_until {
            let lower = rest.to_ascii_lowercase();
            if let Some(idx) = lower.find(close_tag) {
                let after = &rest[idx..];
                if let Some(gt) = after.find('>') {
                    rest = &after[gt + 1..];
                } else {
                    rest = "";
                }
            } else {
                rest = "";
            }
            skip_until = None;
            continue;
        }

        if rest.starts_with("<!--") {
            let end = rest.find("-->").map(|i| i + 3).unwrap_or(rest.len());
            rest = &rest[end..];
            continue;
        }

        if rest.starts_with('<') {
            if let Some(gt) = find_tag_end(rest) {
                let tag_inner = rest[1..gt].trim();
                rest = &rest[gt + 1..];
                let closing = tag_inner.starts_with('/');
                let name = tag_inner
                    .trim_start_matches('/')
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !closing {
                    match name.as_str() {
                        "script" => {
                            skip_until = Some("</script");
                            continue;
                        }
                        "style" => {
                            skip_until = Some("</style");
                            continue;
                        }
                        "head" => {
                            skip_until = Some("</head");
                            continue;
                        }
                        "noscript" => {
                            skip_until = Some("</noscript");
                            continue;
                        }
                        _ => {}
                    }
                }
                match name.as_str() {
                    "h1" | "h2" | "h3" | "h4" => {
                        if !closing {
                            if has_output {
                                out.push_str(r"\par ");
                            }
                            let scale = match name.as_str() {
                                "h1" => base_pt + 6,
                                "h2" => base_pt + 4,
                                "h3" => base_pt + 2,
                                _ => base_pt + 1,
                            };
                            out.push_str(&format!(r"\b\cf{CF_KEY}\fs{} ", scale * 2));
                            last_was_space = true;
                        } else {
                            out.push_str(&format!(r"\b0\cf{CF_TEXT}\fs{}\par ", base_pt * 2));
                            last_was_space = true;
                            has_output = true;
                        }
                    }
                    "br" => {
                        out.push_str(r"\line ");
                        last_was_space = true;
                        has_output = true;
                    }
                    "hr" => {
                        if has_output {
                            out.push_str(r"\par ");
                        }
                        push_colored(out, CF_MUTED, "────────────────────────────────────────");
                        out.push_str(r"\par ");
                        last_was_space = true;
                        has_output = true;
                    }
                    "p" | "div" | "section" | "article" | "blockquote" => {
                        if has_output && (!last_was_space || closing) {
                            out.push_str(r"\par ");
                        }
                        last_was_space = true;
                    }
                    "tr" => {
                        if !closing {
                            row_cell_count = 0;
                        }
                        if has_output && (!last_was_space || closing) {
                            out.push_str(r"\par ");
                        }
                        last_was_space = true;
                    }
                    "td" | "th" => {
                        if !closing {
                            if row_cell_count > 0 {
                                push_colored(out, CF_MUTED, "  |  ");
                                push_colored(out, CF_TEXT, "");
                                has_output = true;
                            }
                            row_cell_count += 1;
                            if name == "th" {
                                bold += 1;
                                if bold == 1 {
                                    out.push_str(r"\b ");
                                }
                            }
                            last_was_space = true;
                        } else if name == "th" && bold > 0 {
                            bold -= 1;
                            if bold == 0 {
                                out.push_str(r"\b0 ");
                            }
                        }
                    }
                    "ol" => {
                        if !closing {
                            list_stack.push(HtmlListKind::Ordered(0));
                        } else {
                            list_stack.pop();
                        }
                    }
                    "ul" => {
                        if !closing {
                            list_stack.push(HtmlListKind::Unordered);
                        } else {
                            list_stack.pop();
                        }
                    }
                    "li" => {
                        if !closing {
                            if has_output {
                                out.push_str(r"\par ");
                            }
                            let depth = list_stack.len().max(1);
                            let indent = "  ".repeat(depth);
                            let marker = match list_stack.last_mut() {
                                Some(HtmlListKind::Ordered(n)) => {
                                    *n += 1;
                                    format!("{indent}{n}. ")
                                }
                                _ => format!("{indent}• "),
                            };
                            push_colored(out, CF_KEY, &marker);
                            push_colored(out, CF_TEXT, "");
                            last_was_space = true;
                            has_output = true;
                        }
                    }
                    "img" => {
                        if !closing && let Some(alt) = extract_tag_attr(tag_inner, "alt") {
                            let alt_trim = alt.trim();
                            if !alt_trim.is_empty() {
                                if !last_was_space && has_output {
                                    out.push(' ');
                                }
                                push_colored(out, CF_MUTED, &format!("[Image: {alt_trim}]"));
                                push_colored(out, CF_TEXT, "");
                                last_was_space = false;
                                has_output = true;
                            }
                        }
                    }
                    "b" | "strong" => {
                        if !closing {
                            bold += 1;
                            if bold == 1 {
                                out.push_str(r"\b ");
                            }
                        } else if bold > 0 {
                            bold -= 1;
                            if bold == 0 {
                                out.push_str(r"\b0 ");
                            }
                        }
                    }
                    "i" | "em" => {
                        if !closing {
                            italic += 1;
                            if italic == 1 {
                                out.push_str(r"\i ");
                            }
                        } else if italic > 0 {
                            italic -= 1;
                            if italic == 0 {
                                out.push_str(r"\i0 ");
                            }
                        }
                    }
                    "code" | "pre" => {
                        if !closing {
                            code += 1;
                            if code == 1 {
                                out.push_str(&format!(r"\f1\cf{CF_NUMBER} "));
                            }
                            if name == "pre" && has_output {
                                out.push_str(r"\par ");
                            }
                        } else if code > 0 {
                            code -= 1;
                            if code == 0 {
                                out.push_str(&format!(r"\f0\cf{CF_TEXT} "));
                            }
                            if name == "pre" {
                                out.push_str(r"\par ");
                            }
                        }
                    }
                    "a" => {
                        if !closing {
                            out.push_str(&format!(r"\ul\cf{CF_KEYWORD} "));
                        } else {
                            out.push_str(&format!(r"\ulnone\cf{CF_TEXT} "));
                        }
                    }
                    _ => {}
                }
                continue;
            }
            let chunk = decode_html_entities(rest);
            let text = if code > 0 {
                chunk
            } else {
                collapse_html_whitespace(&chunk, &mut last_was_space)
            };
            if !text.is_empty() {
                push_rtf_escaped(out, &text);
            }
            break;
        }

        let next_lt = rest.find('<').unwrap_or(rest.len());
        let chunk = decode_html_entities(&rest[..next_lt]);
        rest = &rest[next_lt..];
        let text = if code > 0 {
            chunk
        } else {
            collapse_html_whitespace(&chunk, &mut last_was_space)
        };
        if !text.is_empty() {
            push_rtf_escaped(out, &text);
            has_output = true;
        }
    }
}

fn collapse_html_whitespace(s: &str, last_was_space: &mut bool) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !*last_was_space {
                out.push(' ');
                *last_was_space = true;
            }
        } else {
            out.push(ch);
            *last_was_space = false;
        }
    }
    out
}

fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        if let Some(semi) = rest[..rest.len().min(12)].find(';') {
            let ent = &rest[1..semi];
            let decoded = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "ndash" => Some('–'),
                "mdash" => Some('—'),
                "hellip" => Some('…'),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_formats_pdf_and_video_extensions() {
        assert_eq!(classify_text_format("md"), TextFormatKind::Markdown);
        assert_eq!(classify_text_format("markdown"), TextFormatKind::Markdown);
        assert_eq!(classify_text_format("json"), TextFormatKind::Json);
        assert_eq!(classify_text_format("jsonc"), TextFormatKind::Json);
        assert_eq!(classify_text_format("xml"), TextFormatKind::Xml);
        assert_eq!(classify_text_format("svg"), TextFormatKind::Xml);
        assert_eq!(classify_text_format("html"), TextFormatKind::Html);
        assert_eq!(classify_text_format("rs"), TextFormatKind::Plain);
        assert!(is_pdf_ext("pdf"));
        assert!(!is_pdf_ext("txt"));
        assert!(is_video_ext("mp4"));
        assert!(is_video_ext("mkv"));
        assert!(!is_video_ext("mp3"));
        assert_eq!(format_duration_mmss(0), "0:00");
        assert_eq!(format_duration_mmss(75), "1:15");
        assert_eq!(format_duration_mmss(3661), "1:01:01");
    }

    #[test]
    fn markdown_rtf_renders_headings_code_lists_and_unicode() {
        let p = Palette::light();
        let rtf = render_text_to_rtf(
            TextFormatKind::Markdown,
            "# Title — café\n\n- **Bold** & `code`\n\n```rust\nlet x = 1;\n```\n",
            &p,
            10,
        );
        assert!(rtf.starts_with(r"{\rtf1\ansi"));
        assert!(rtf.ends_with('}'));
        assert!(rtf.contains(r"\b\cf3\fs32 Title"));
        assert!(rtf.contains(r"\f1\cf5 code"));
        assert!(rtf.contains("caf\\u233?"));
    }

    #[test]
    fn json_rtf_pretty_prints_valid_and_falls_back_on_partial_json() {
        let p = Palette::dark();
        let rtf = render_text_to_rtf(
            TextFormatKind::Json,
            r#"{"name":"LightCommander","count":42,"ok":true}"#,
            &p,
            10,
        );
        assert!(rtf.contains("LightCommander"));
        assert!(rtf.contains("42"));
        assert!(rtf.contains("true"));
        assert!(rtf.contains(r"\par "));

        // Truncated/invalid JSON fallback still highlights cleanly without panicking.
        let partial = render_text_to_rtf(TextFormatKind::Json, r#"{"a": 1, "b":"#, &p, 10);
        assert!(partial.starts_with(r"{\rtf1"));
        assert!(partial.contains("1"));
    }

    #[test]
    fn xml_and_html_rtf_strip_scripts_decode_entities_and_indent_tags() {
        let p = Palette::light();
        let xml_rtf = render_text_to_rtf(
            TextFormatKind::Xml,
            r#"<?xml version="1.0"?><root attr="val"><child>Hello</child></root>"#,
            &p,
            10,
        );
        assert!(xml_rtf.contains("root"));
        assert!(xml_rtf.contains("attr"));
        assert!(xml_rtf.contains("Hello"));

        let html_rtf = render_text_to_rtf(
            TextFormatKind::Html,
            "<html><head><style>body{color:red}</style></head><body><h1>Hi &amp; Welcome</h1><script>evil()</script><p>See <b>this</b> &#8212; now.</p></body></html>",
            &p,
            10,
        );
        assert!(html_rtf.contains("Hi & Welcome"));
        assert!(html_rtf.contains("See "));
        assert!(html_rtf.contains(r"\b this\b0"));
        assert!(!html_rtf.contains("evil()"));
        assert!(!html_rtf.contains("color:red"));
    }

    #[test]
    fn incomplete_html_and_xml_tags_terminate_without_hanging() {
        let p = Palette::light();
        let cases = [
            // Trailing bare '<'
            "<p>Hello</p><",
            "<",
            // Unclosed quoted attribute
            r#"<div data-x="unclosed>after</div>"#,
            r#"<node attr='unclosed><child/>"#,
        ];
        for sample in cases {
            for kind in [TextFormatKind::Html, TextFormatKind::Xml] {
                let rtf = render_text_to_rtf(kind, sample, &p, 10);
                assert!(rtf.starts_with(r"{\rtf1"));
                assert!(rtf.ends_with('}'));
            }
        }

        // Valid tag split right at the 256 KiB Quick Look truncation boundary.
        let cap = 256 * 1024;
        let prefix = "<p>ok</p>".repeat(cap / 9);
        let mut html_split = format!("{prefix}<div class=\"tail\" data-id=\"12345\">done</div>");
        html_split.truncate(cap);
        assert!(html_split.ends_with(|c: char| c != '>'));
        let html_rtf = render_text_to_rtf(TextFormatKind::Html, &html_split, &p, 10);
        assert!(html_rtf.contains("ok"));
        assert!(html_rtf.ends_with('}'));

        let xml_prefix = "<item>v</item>".repeat(cap / 14);
        let mut xml_split = format!("{xml_prefix}<entry attr=\"abcdefghijklm\">end</entry>");
        xml_split.truncate(cap);
        assert!(xml_split.ends_with(|c: char| c != '>'));
        let xml_rtf = render_text_to_rtf(TextFormatKind::Xml, &xml_split, &p, 10);
        assert!(xml_rtf.contains("entry"));
        assert!(xml_rtf.ends_with('}'));
    }

    #[test]
    fn json_preserves_member_order_duplicate_keys_numeric_literals_and_comments() {
        let p = Palette::dark();
        let src = r#"{
  // keep comment
  "z": 1.2300,
  "a": 99999999999999999999999999999,
  "dup": 1,
  "dup": 2
}"#;
        let rtf = render_text_to_rtf(TextFormatKind::Json, src, &p, 10);
        let z_pos = rtf.find("\"z\"").expect("z key");
        let a_pos = rtf.find("\"a\"").expect("a key");
        assert!(z_pos < a_pos, "member order z before a must be preserved");
        assert!(rtf.contains("1.2300"), "trailing decimal zeros preserved");
        assert!(
            rtf.contains("99999999999999999999999999999"),
            "large integer beyond u64 preserved verbatim"
        );
        assert_eq!(
            rtf.matches("\"dup\"").count(),
            2,
            "duplicate keys preserved"
        );
        assert!(rtf.contains("// keep comment"), "JSONC comments preserved");
    }

    #[test]
    fn html_renders_table_cell_separators_ordered_nested_lists_and_img_alt() {
        let p = Palette::light();
        let html = r#"
            <table>
                <tr><th>Item</th><th>Qty</th></tr>
                <tr><td>100</td><td>200</td></tr>
            </table>
            <ol>
                <li>First<ol><li>Sub A</li><li>Sub B</li></ol></li>
                <li>Second</li>
            </ol>
            <img src="https://example.invalid/x.png" alt="Quarterly chart" />
        "#;
        let rtf = render_text_to_rtf(TextFormatKind::Html, html, &p, 10);
        assert!(rtf.contains("100") && rtf.contains("200"));
        assert!(
            !rtf.contains("100200"),
            "adjacent numeric cells must be separated"
        );
        assert!(rtf.contains("  |  "), "table cell separator present");
        assert!(rtf.contains("1. "), "ordered list numbering");
        assert!(rtf.contains("2. "), "ordered list second item");
        assert!(
            rtf.contains("[Image: Quarterly chart]"),
            "img alt text rendered"
        );
    }

    #[test]
    fn xml_preserves_mixed_content_xml_space_preserve_and_cdata() {
        let p = Palette::light();
        let mixed = "<p>Hello <b>world</b>!</p>";
        let mixed_rtf = render_text_to_rtf(TextFormatKind::Xml, mixed, &p, 10);
        assert!(
            mixed_rtf.contains("Hello "),
            "space before inline tag preserved"
        );
        assert!(mixed_rtf.contains("world"));
        assert!(mixed_rtf.contains('!'));
        assert!(
            !mixed_rtf.contains(r"\par "),
            "inline mixed content should not insert paragraph breaks around <b>"
        );

        let preserved = "<code xml:space=\"preserve\">  keep  spaces  </code>";
        let pres_rtf = render_text_to_rtf(TextFormatKind::Xml, preserved, &p, 10);
        assert!(pres_rtf.contains("  keep  spaces  "));

        let cdata = "<doc><![CDATA[  raw <text>  ]]></doc>";
        let cdata_rtf = render_text_to_rtf(TextFormatKind::Xml, cdata, &p, 10);
        assert!(cdata_rtf.contains("<![CDATA[  raw <text>  ]]>"));
    }
}
