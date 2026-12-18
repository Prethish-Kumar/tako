//! A small Markdown block parser for agent replies (no UI here, so it's unit-tested).
//! Inline formatting (`code`, **bold**, *italic*, [links](…)) is left in the text for the
//! renderer. Works on half-streamed text: an unclosed code fence is still a code block.

#[derive(Clone, Debug, PartialEq)]
pub enum MdBlock {
    /// level 1–6
    Heading(u8, String),
    /// Soft-wrapped lines joined with spaces.
    Para(String),
    /// `- item`, `* item`, `+ item`; depth from indentation. Task items get ☐ / ☑.
    Bullet { depth: usize, text: String },
    Numbered { depth: usize, n: String, text: String },
    Quote(String),
    Code { lang: String, text: String },
    Table { head: Vec<String>, rows: Vec<Vec<String>> },
    Rule,
}

fn indent(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ' || *c == '\t').map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

fn heading(line: &str) -> Option<(u8, String)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
        Some((hashes as u8, line[hashes..].trim().trim_end_matches('#').trim().to_string()))
    } else {
        None
    }
}

fn is_rule(t: &str) -> bool {
    let s: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    s.len() >= 3 && (s.chars().all(|c| c == '-') || s.chars().all(|c| c == '*') || s.chars().all(|c| c == '_'))
}

fn bullet(t: &str) -> Option<String> {
    let rest = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("+ "))?;
    Some(if let Some(r) = rest.strip_prefix("[ ] ") {
        format!("☐ {r}")
    } else if let Some(r) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
        format!("☑ {r}")
    } else {
        rest.to_string()
    })
}

fn numbered(t: &str) -> Option<(String, String)> {
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let rest = &t[digits..];
    let rest = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))?;
    Some((t[..digits].to_string(), rest.to_string()))
}

fn cells(t: &str) -> Vec<String> {
    let t = t.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    t.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_table_sep(t: &str) -> bool {
    let t = t.trim();
    t.contains('-') && t.contains('|') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

pub fn parse(src: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out: Vec<MdBlock> = vec![];
    let mut para: Vec<String> = vec![];
    let flush = |para: &mut Vec<String>, out: &mut Vec<MdBlock>| {
        if !para.is_empty() {
            out.push(MdBlock::Para(para.join(" ")));
            para.clear();
        }
    };
    // the previous line belonged to a list item, so indented text continues it
    let mut in_item = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim();
        // fenced code
        if let Some(lang) = t.strip_prefix("```").or_else(|| t.strip_prefix("~~~")) {
            flush(&mut para, &mut out);
            in_item = false;
            let fence = &t[..3];
            let mut body: Vec<&str> = vec![];
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with(fence) {
                body.push(lines[i]);
                i += 1;
            }
            out.push(MdBlock::Code { lang: lang.trim().to_string(), text: body.join("\n") });
            i += 1;
            continue;
        }
        if t.is_empty() {
            flush(&mut para, &mut out);
            in_item = false;
            i += 1;
            continue;
        }
        // tables: a header row followed by a |---|---| separator
        if t.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1]) {
            flush(&mut para, &mut out);
            in_item = false;
            let head = cells(t);
            let mut rows = vec![];
            i += 2;
            while i < lines.len() && lines[i].trim().contains('|') && !lines[i].trim().is_empty() {
                let mut r = cells(lines[i]);
                r.resize(head.len(), String::new());
                rows.push(r);
                i += 1;
            }
            out.push(MdBlock::Table { head, rows });
            continue;
        }
        if let Some((level, text)) = heading(t) {
            flush(&mut para, &mut out);
            in_item = false;
            out.push(MdBlock::Heading(level, text));
        } else if is_rule(t) {
            flush(&mut para, &mut out);
            in_item = false;
            out.push(MdBlock::Rule);
        } else if let Some(text) = bullet(t) {
            flush(&mut para, &mut out);
            out.push(MdBlock::Bullet { depth: (indent(line) / 2).min(4), text });
            in_item = true;
        } else if let Some((n, text)) = numbered(t) {
            flush(&mut para, &mut out);
            out.push(MdBlock::Numbered { depth: (indent(line) / 3).min(4), n, text });
            in_item = true;
        } else if let Some(q) = t.strip_prefix('>') {
            flush(&mut para, &mut out);
            in_item = false;
            let q = q.trim();
            match out.last_mut() {
                Some(MdBlock::Quote(prev)) if i > 0 && lines[i - 1].trim().starts_with('>') => {
                    prev.push(' ');
                    prev.push_str(q);
                }
                _ => out.push(MdBlock::Quote(q.to_string())),
            }
        } else if in_item {
            // wrapped continuation of the list item above
            match out.last_mut() {
                Some(MdBlock::Bullet { text, .. }) | Some(MdBlock::Numbered { text, .. }) => {
                    text.push(' ');
                    text.push_str(t);
                }
                _ => para.push(t.to_string()),
            }
        } else {
            para.push(t.to_string());
        }
        i += 1;
    }
    flush(&mut para, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::{MdBlock::*, parse};

    #[test]
    fn blocks() {
        let src = "It's **Complyance**, an e-invoicing platform.\nThe README is a one-liner, so I worked\nthis out from the code.\n\n## What it does\n\n- **Countries:** UAE (AE), Saudi Arabia (SA)\n  and Germany (DE)\n- Main flow: `packages/GETS`\n  - nested\n- [x] done\n1. first\n2) second\n\n## Layout\n\n| Area | What's there |\n|---|:---:|\n| `apps/one-platform` | Customer portal |\n| `packages/GETS` | Rules engine | extra |\n\n> quoted\n> more\n\n---\n\n```rust\nfn main() {}\n\nlet x = 1;\n```\n\n# Top\nlast line";
        assert_eq!(
            parse(src),
            vec![
                Para("It's **Complyance**, an e-invoicing platform. The README is a one-liner, so I worked this out from the code.".into()),
                Heading(2, "What it does".into()),
                Bullet { depth: 0, text: "**Countries:** UAE (AE), Saudi Arabia (SA) and Germany (DE)".into() },
                Bullet { depth: 0, text: "Main flow: `packages/GETS`".into() },
                Bullet { depth: 1, text: "nested".into() },
                Bullet { depth: 0, text: "☑ done".into() },
                Numbered { depth: 0, n: "1".into(), text: "first".into() },
                Numbered { depth: 0, n: "2".into(), text: "second".into() },
                Heading(2, "Layout".into()),
                Table {
                    head: vec!["Area".into(), "What's there".into()],
                    rows: vec![vec!["`apps/one-platform`".into(), "Customer portal".into()], vec!["`packages/GETS`".into(), "Rules engine".into()]],
                },
                Quote("quoted more".into()),
                Rule,
                Code { lang: "rust".into(), text: "fn main() {}\n\nlet x = 1;".into() },
                Heading(1, "Top".into()),
                Para("last line".into()),
            ]
        );
    }

    #[test]
    fn streaming_partials() {
        // an unclosed fence is still code; a table without its separator yet is still text
        assert_eq!(parse("Here:\n```sh\nls -la"), vec![Para("Here:".into()), Code { lang: "sh".into(), text: "ls -la".into() }]);
        assert_eq!(parse("| a | b |"), vec![Para("| a | b |".into())]);
        assert_eq!(parse("**bold"), vec![Para("**bold".into())]);
        assert_eq!(parse(""), vec![]);
        assert_eq!(parse("#hashtag"), vec![Para("#hashtag".into())]);
        assert_eq!(parse("- "), vec![Para("-".into())]);
    }
}
