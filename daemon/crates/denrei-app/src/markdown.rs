//! What a reply says without its Markdown, for a place with room for a line of it.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::text::LINE_ENDS;

/// The last line of `markdown` that says something, without the marks around and before it.
/// `None` for a text that says nothing but marks.
pub(crate) fn last_line(markdown: &str) -> Option<String> {
    let mut said = Said::default();
    // The numbers of the lists around, for those that have some.
    let mut lists = Vec::new();
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        match event {
            Event::Start(Tag::List(first)) => {
                said.end();
                lists.push(first);
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                said.end();
                if let Some(Some(number)) = lists.last_mut() {
                    said.line = format!("{number}. ");
                    said.mark = said.line.len();
                    *number += 1;
                }
            }
            Event::Start(Tag::TableCell) => said.cell = !said.line.trim().is_empty(),
            Event::Text(text) => {
                // A mark that marks nothing is a text of its own.
                let before = markdown[..range.start].chars().next_back();
                if &*text == "*" && before != Some('\\') {
                    said.stars.push((range.start, said.line.len()));
                }
                said.add(&text);
            }
            Event::Code(text) | Event::Html(text) => said.add(&text),
            Event::InlineHtml(tag) if breaks(&tag) => {
                if !said.cell {
                    said.line.push(' ');
                }
            }
            Event::InlineHtml(tag) => said.add(&tag),
            Event::SoftBreak | Event::HardBreak | Event::Rule => said.end(),
            Event::Start(
                Tag::Paragraph | Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::HtmlBlock,
            ) if said.line.len() > said.mark => said.end(),
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::Item
                | TagEnd::CodeBlock
                | TagEnd::HtmlBlock
                | TagEnd::TableHead
                | TagEnd::TableRow,
            ) => said.end(),
            _ => {}
        }
    }
    said.end();
    said.last
}

/// Whether `tag` is a `<br>`, which agents break the lines of a table's cell with.
fn breaks(tag: &str) -> bool {
    let name = tag.trim_matches(['<', '>', '/', ' ']);
    !tag.starts_with("</") && name.eq_ignore_ascii_case("br")
}

#[derive(Default)]
struct Said {
    last: Option<String>,
    line: String,
    /// How much of `line` is the number of a list's item.
    mark: usize,
    /// A table's cell began, after others that say something.
    cell: bool,
    /// Where stars that mark nothing are, in the Markdown and in `line`.
    stars: Vec<(usize, usize)>,
}

impl Said {
    /// Adds `text`, whose lines are lines.
    fn add(&mut self, text: &str) {
        for (n, line) in text.split(LINE_ENDS).enumerate() {
            if n > 0 {
                self.end();
            }
            if self.cell && line.trim().is_empty() {
                continue;
            }
            if std::mem::take(&mut self.cell) {
                self.line.push_str(" · ");
            }
            self.line.push_str(line);
        }
    }

    fn end(&mut self) {
        self.bold();
        if !self.line[self.mark..].trim().is_empty() {
            self.last = Some(self.line.trim().to_owned());
        }
        self.line.clear();
        self.mark = 0;
        self.cell = false;
        self.stars.clear();
    }

    /// Takes out the `**` around something that Markdown doesn't take for bold, as next to
    /// Japanese brackets: `**「完了」**です`. One alone is no mark (`2**10`).
    fn bold(&mut self) {
        let mut marks = Vec::new();
        let mut stars = self.stars.iter().peekable();
        while let Some((at, place)) = stars.next() {
            if stars.next_if(|(next, _)| *next == at + 1).is_some() {
                marks.push(*place);
            }
        }
        marks.truncate(marks.len() / 2 * 2);
        if marks.is_empty() {
            return;
        }
        let mut line = String::with_capacity(self.line.len());
        let mut from = 0;
        for place in marks {
            line.push_str(&self.line[from..place]);
            from = place + 2;
        }
        line.push_str(&self.line[from..]);
        self.line = line;
    }
}

#[cfg(test)]
mod tests {
    use super::last_line;

    #[test]
    fn a_line_is_said_without_its_marks() {
        for (markdown, said) in [
            ("Done.", "Done."),
            ("First\n\nThen  \nlast\n\n", "last"),
            ("one\u{2028}two", "two"),
            ("**完了しました**", "完了しました"),
            ("**「完了」**しました", "「完了」しました"),
            ("**「a」**と**「b」**の`**c**`", "「a」と「b」の**c**"),
            (
                "`npm test` を実行してください",
                "npm test を実行してください",
            ),
            (
                "- one\n- テストは*全部*通りました",
                "テストは全部通りました",
            ),
            (
                "1. one\n2. two\n   - deep\n3. ~~three~~ four",
                "3. three four",
            ),
            ("4) one\n\n5) two", "5. two"),
            ("# Title", "Title"),
            ("> quoted\n> **twice**", "twice"),
            ("See [the page](https://example.com/a_b).", "See the page."),
            ("![A chart](chart.png)", "A chart"),
            ("| a | b |\n|---|---|\n| `1` | **2** |", "1 · 2"),
            (
                "Run:\n\n```sh\nls *.txt\nmake **all**\n```\n",
                "make **all**",
            ),
            ("Run:\n\n```sh\nls", "ls"),
            ("Text\n\n---", "Text"),
            ("a<br>b <b>c</b>", "a b <b>c</b>"),
            ("a<BR />b<bravo>c", "a b<bravo>c"),
            ("| a | b |\n|---|---|\n| | |", "a · b"),
            ("| a | b |\n|---|---|\n| | c |", "c"),
            ("| a | b |\n|---|---|\n| <br> | c |", "c"),
            ("| a | b |\n|---|---|\n| c | <br>d |", "c · d"),
            ("| a | b |\n|---|---|\n| c | <br> <br> |", "c"),
            ("1. \n2. two\n3.", "2. two"),
            // Not marks.
            ("2**10 is 1024", "2**10 is 1024"),
            (r"\*\*not bold\*\*", "**not bold**"),
            ("snake_case_name and a_b", "snake_case_name and a_b"),
            ("#1 and - and 3 > 2", "#1 and - and 3 > 2"),
            ("~/src and ~/bin", "~/src and ~/bin"),
            ("&lt;div&gt;", "<div>"),
        ] {
            assert_eq!(last_line(markdown).as_deref(), Some(said), "{markdown}");
        }
        for nothing in ["", " \n\n", "---", "```\n```", "![](a.png)"] {
            assert_eq!(last_line(nothing), None, "{nothing}");
        }
    }

    #[test]
    fn a_long_line_takes_no_longer_for_each_mark() {
        let line = "**「完了」**です".repeat(50_000);
        let said = last_line(&line).unwrap();
        assert_eq!(said, "「完了」です".repeat(50_000));
    }
}
