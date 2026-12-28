use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// Frontend-independent Markdown styling. The terminal and desktop renderers
/// translate these flags into their own color and typography systems.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkdownStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: bool,
    pub strike: bool,
    pub muted: bool,
}

impl MarkdownStyle {
    fn union(self, other: Self) -> Self {
        Self {
            bold: self.bold || other.bold,
            italic: self.italic || other.italic,
            code: self.code || other.code,
            link: self.link || other.link,
            strike: self.strike || other.strike,
            muted: self.muted || other.muted,
        }
    }

    fn bold() -> Self {
        Self {
            bold: true,
            ..Self::default()
        }
    }

    fn italic() -> Self {
        Self {
            italic: true,
            ..Self::default()
        }
    }

    fn code() -> Self {
        Self {
            code: true,
            ..Self::default()
        }
    }

    fn link() -> Self {
        Self {
            link: true,
            ..Self::default()
        }
    }

    fn strike() -> Self {
        Self {
            strike: true,
            ..Self::default()
        }
    }

    fn muted() -> Self {
        Self {
            muted: true,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSpan {
    pub text: String,
    pub style: MarkdownStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownLineKind {
    Paragraph,
    Heading(u8),
    ListItem,
    CodeBlock,
    Quote,
    TableHead,
    TableRow,
    Rule,
    Blank,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownLine {
    pub kind: MarkdownLineKind,
    /// A visual prefix such as a list marker or quote bar. It is kept
    /// separate from the inline spans so both frontends can style it.
    pub prefix: String,
    pub spans: Vec<MarkdownSpan>,
}

impl MarkdownLine {
    fn new(kind: MarkdownLineKind, prefix: String) -> Self {
        Self {
            kind,
            prefix,
            spans: Vec::new(),
        }
    }

    fn blank() -> Self {
        Self::new(MarkdownLineKind::Blank, String::new())
    }
}

#[derive(Debug, Clone)]
struct ListContext {
    ordered: bool,
    next: u64,
}

#[derive(Debug, Clone)]
struct ItemPrefix {
    base: String,
}

/// Parse CommonMark with the GitHub extensions used by Hermorah. The result
/// is a sequence of visual lines rather than HTML, so no frontend has to
/// maintain a second Markdown parser.
pub fn parse(markdown: &str) -> Vec<MarkdownLine> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let mut renderer = MarkdownRenderer::default();
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Start(tag) => renderer.start_tag(tag),
            Event::End(tag) => renderer.end_tag(tag),
            Event::Text(text) => renderer.push_text(text.as_ref(), MarkdownStyle::default()),
            Event::Code(code) => renderer.push_text(code.as_ref(), MarkdownStyle::code()),
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                renderer.push_text(math.as_ref(), MarkdownStyle::code())
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                renderer.push_text(html.as_ref(), MarkdownStyle::muted())
            }
            Event::FootnoteReference(label) => {
                renderer.push_span(format!("[^{label}]"), MarkdownStyle::link())
            }
            Event::SoftBreak | Event::HardBreak => renderer.finish_current(),
            Event::Rule => renderer.push_rule(),
            Event::TaskListMarker(checked) => renderer.push_task_marker(checked),
        }
    }
    renderer.finish()
}

#[derive(Default)]
struct MarkdownRenderer {
    lines: Vec<MarkdownLine>,
    current: Option<MarkdownLine>,
    continuation_prefix: String,
    block_kind: Option<MarkdownLineKind>,
    styles: Vec<MarkdownStyle>,
    links: Vec<String>,
    lists: Vec<ListContext>,
    current_item: Option<ItemPrefix>,
    quote_depth: usize,
}

impl MarkdownRenderer {
    fn quote_prefix(&self) -> String {
        "│ ".repeat(self.quote_depth)
    }

    fn active_style(&self) -> MarkdownStyle {
        self.styles
            .iter()
            .fold(MarkdownStyle::default(), |style, next| style.union(*next))
    }

    fn begin_block(&mut self, kind: MarkdownLineKind, prefix: String) {
        self.finish_current();
        let kind = if kind == MarkdownLineKind::Paragraph && self.quote_depth > 0 {
            MarkdownLineKind::Quote
        } else {
            kind
        };
        self.block_kind = Some(kind);
        self.continuation_prefix = prefix.clone();
        self.current = Some(MarkdownLine::new(kind, prefix));
    }

    fn begin_continuation(&mut self) {
        let kind = self.block_kind.unwrap_or(MarkdownLineKind::Paragraph);
        self.current = Some(MarkdownLine::new(kind, self.continuation_prefix.clone()));
    }

    fn finish_current(&mut self) {
        let Some(line) = self.current.take() else {
            return;
        };
        self.continuation_prefix = if line.kind == MarkdownLineKind::ListItem {
            " ".repeat(line.prefix.chars().count())
        } else {
            line.prefix.clone()
        };
        if !line.prefix.is_empty()
            || !line.spans.is_empty()
            || matches!(
                line.kind,
                MarkdownLineKind::CodeBlock
                    | MarkdownLineKind::TableHead
                    | MarkdownLineKind::TableRow
            )
        {
            self.lines.push(line);
        }
    }

    fn push_blank(&mut self) {
        self.finish_current();
        if self.lines.last().map(|line| line.kind) != Some(MarkdownLineKind::Blank) {
            self.lines.push(MarkdownLine::blank());
        }
    }

    fn push_span(&mut self, text: impl Into<String>, style: MarkdownStyle) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        if self.current.is_none() {
            self.begin_continuation();
        }
        let current = self.current.as_mut().expect("Markdown line initialized");
        if let Some(last) = current.spans.last_mut() {
            if last.style == style {
                last.text.push_str(&text);
                return;
            }
        }
        current.spans.push(MarkdownSpan { text, style });
    }

    fn push_text(&mut self, text: &str, extra_style: MarkdownStyle) {
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            if self.current.is_none() {
                self.begin_continuation();
            }
            self.push_span(part, self.active_style().union(extra_style));
            if parts.peek().is_some() {
                self.finish_current();
            }
        }
    }

    fn start_list_item(&mut self) {
        self.finish_current();
        let depth = self.lists.len().saturating_sub(1);
        let Some(list) = self.lists.last_mut() else {
            self.begin_block(MarkdownLineKind::Paragraph, self.quote_prefix());
            return;
        };
        let marker = if list.ordered {
            let number = list.next;
            list.next += 1;
            format!("{number}. ")
        } else {
            "• ".to_string()
        };
        let base = format!("{}{}", self.quote_prefix(), "  ".repeat(depth));
        let prefix = format!("{base}{marker}");
        self.current_item = Some(ItemPrefix { base });
        self.block_kind = Some(MarkdownLineKind::ListItem);
        self.continuation_prefix = " ".repeat(prefix.chars().count());
        self.current = Some(MarkdownLine::new(MarkdownLineKind::ListItem, prefix));
    }

    fn push_task_marker(&mut self, checked: bool) {
        let Some(item) = self.current_item.take() else {
            return;
        };
        let marker = if checked { "☑ " } else { "☐ " };
        let prefix = format!("{}{marker}", item.base);
        if let Some(current) = self.current.as_mut() {
            current.prefix = prefix.clone();
        }
        self.continuation_prefix = " ".repeat(prefix.chars().count());
    }

    fn push_rule(&mut self) {
        self.finish_current();
        self.lines.push(MarkdownLine {
            kind: MarkdownLineKind::Rule,
            prefix: String::new(),
            spans: vec![MarkdownSpan {
                text: "────────".to_string(),
                style: MarkdownStyle::default(),
            }],
        });
        self.push_blank();
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.begin_block(MarkdownLineKind::Paragraph, self.quote_prefix()),
            Tag::Heading { level, .. } => {
                self.begin_block(MarkdownLineKind::Heading(level as u8), self.quote_prefix())
            }
            Tag::BlockQuote(_) => {
                self.finish_current();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(_) => self.begin_block(MarkdownLineKind::CodeBlock, self.quote_prefix()),
            Tag::HtmlBlock => self.begin_block(MarkdownLineKind::Paragraph, self.quote_prefix()),
            Tag::List(number) => {
                self.finish_current();
                self.lists.push(ListContext {
                    ordered: number.is_some(),
                    next: number.unwrap_or(1),
                });
            }
            Tag::Item => self.start_list_item(),
            Tag::FootnoteDefinition(label) => {
                self.begin_block(MarkdownLineKind::Paragraph, self.quote_prefix());
                self.push_span(format!("[^{label}]: "), MarkdownStyle::muted());
            }
            Tag::DefinitionListTitle | Tag::DefinitionListDefinition => {
                self.begin_block(MarkdownLineKind::Paragraph, self.quote_prefix())
            }
            Tag::Table(_) => self.finish_current(),
            Tag::TableHead => self.begin_block(MarkdownLineKind::TableHead, self.quote_prefix()),
            Tag::TableRow => self.begin_block(MarkdownLineKind::TableRow, self.quote_prefix()),
            Tag::TableCell => {
                if self.current.is_none() {
                    self.begin_continuation();
                }
                if self
                    .current
                    .as_ref()
                    .is_some_and(|line| !line.spans.is_empty())
                {
                    self.push_span(" │ ", MarkdownStyle::muted());
                }
            }
            Tag::Emphasis => self.styles.push(MarkdownStyle::italic()),
            Tag::Strong => self.styles.push(MarkdownStyle::bold()),
            Tag::Strikethrough => self.styles.push(MarkdownStyle::strike()),
            Tag::Link { dest_url, .. } => {
                self.styles.push(MarkdownStyle::link());
                self.links.push(dest_url.to_string());
            }
            Tag::Image { dest_url, .. } => {
                self.push_span("image: ", MarkdownStyle::muted());
                self.styles.push(MarkdownStyle::link());
                self.links.push(dest_url.to_string());
            }
            Tag::MetadataBlock(_) => {
                self.begin_block(MarkdownLineKind::CodeBlock, self.quote_prefix())
            }
            Tag::DefinitionList | Tag::Subscript | Tag::Superscript => {}
        }
    }

    fn end_tag(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.finish_current();
                if self.lists.is_empty() && self.quote_depth == 0 {
                    self.push_blank();
                }
            }
            TagEnd::Heading(_) => self.push_blank(),
            TagEnd::CodeBlock => self.push_blank(),
            TagEnd::BlockQuote(_) => {
                self.finish_current();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if self.quote_depth == 0 {
                    self.push_blank();
                }
            }
            TagEnd::HtmlBlock | TagEnd::MetadataBlock(_) => self.push_blank(),
            TagEnd::List(_) => {
                self.finish_current();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.push_blank();
                }
            }
            TagEnd::Item => {
                self.finish_current();
                self.current_item = None;
            }
            TagEnd::FootnoteDefinition => self.push_blank(),
            TagEnd::DefinitionList => self.push_blank(),
            TagEnd::DefinitionListTitle | TagEnd::DefinitionListDefinition => self.finish_current(),
            TagEnd::TableHead | TagEnd::TableRow => self.finish_current(),
            TagEnd::TableCell => {}
            TagEnd::Table => self.push_blank(),
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                if let Some(url) = self.links.pop() {
                    self.push_span(format!(" ({url})"), MarkdownStyle::muted());
                }
            }
            TagEnd::Subscript | TagEnd::Superscript => {}
        }
    }

    fn finish(mut self) -> Vec<MarkdownLine> {
        self.finish_current();
        while self
            .lines
            .last()
            .is_some_and(|line| line.kind == MarkdownLineKind::Blank)
        {
            self.lines.pop();
        }
        self.lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain_text(lines: &[MarkdownLine]) -> String {
        lines
            .iter()
            .map(|line| {
                let mut text = line.prefix.clone();
                text.push_str(
                    &line
                        .spans
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect::<String>(),
                );
                text
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn parses_inline_markdown_without_delimiters() {
        let lines = parse("# Archive\n\nA **bold** and *soft* `code` [link](https://example.com).");
        let text = plain_text(&lines);
        assert!(text.contains("Archive"));
        assert!(text.contains("A bold and soft code link (https://example.com)."));
        assert!(!text.contains("**bold**"));
        assert!(lines
            .iter()
            .any(|line| line.kind == MarkdownLineKind::Heading(1)));
        assert!(lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.style.bold)));
        assert!(lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.style.italic)));
        assert!(lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.style.code)));
        assert!(lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.style.link)));
    }

    #[test]
    fn renders_lists_tasks_code_and_tables() {
        let lines = parse("- [x] done\n- [ ] todo\n\n```rust\nfn main() {}\n```\n\n| A | B |\n| - | - |\n| 1 | 2 |");
        let text = plain_text(&lines);
        assert!(text.contains("☑ done"));
        assert!(text.contains("☐ todo"));
        assert!(text.contains("fn main() {}"));
        assert!(text.contains("A │ B"));
        assert!(lines
            .iter()
            .any(|line| line.kind == MarkdownLineKind::CodeBlock));
        assert!(lines
            .iter()
            .any(|line| line.kind == MarkdownLineKind::TableHead));
    }

    #[test]
    fn preserves_blank_code_block_lines() {
        let lines = parse("```text\nfirst\n\nthird\n```");
        assert!(plain_text(&lines).contains("first\n\nthird"));
    }

    #[test]
    fn preserves_source_line_breaks_and_nested_list_indentation() {
        let lines = parse("first\nsecond\n\n- outer\n  - inner");
        let text = plain_text(&lines);
        assert!(text.contains("first\nsecond"));
        assert!(text.contains("• outer"));
        assert!(text.contains("  • inner"));
    }
}
