//! Render one guide to HTML and collect what the page and search need.

use pulldown_cmark::{
    CodeBlockKind, CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd, html,
};

use crate::links::Target;
use crate::slug::Slugger;
use crate::text::{collapse_whitespace, escape_html, truncate_words};

/// A heading below the page title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    pub id: String,
}

/// The searchable text under one heading. The text before the first
/// heading below the title has an empty `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub id: String,
    pub text: String,
}

#[derive(Debug)]
pub struct Rendered {
    pub title: String,
    pub description: String,
    pub html: String,
    pub headings: Vec<Heading>,
    pub sections: Vec<Section>,
    pub words: usize,
}

fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
}

fn level_number(level: HeadingLevel) -> u8 {
    level as u8
}

/// Plain text of a run of inline events.
fn plain_text(events: &[Event]) -> String {
    let mut s = String::new();
    for e in events {
        match e {
            Event::Text(t) | Event::Code(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                s.push_str(t)
            }
            Event::SoftBreak | Event::HardBreak => s.push(' '),
            _ => {}
        }
    }
    collapse_whitespace(&s)
}

/// Index of the event that closes the tag opened at `start`.
fn matching_end(events: &[Event], start: usize) -> usize {
    let mut depth = 0usize;
    for (i, e) in events.iter().enumerate().skip(start) {
        match e {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    events.len() - 1
}

/// Title and anchors of a document, in the order GitHub assigns them.
pub fn outline(markdown: &str) -> (Option<String>, Vec<Heading>) {
    let events: Vec<Event> = Parser::new_ext(markdown, options()).collect();
    let mut slugger = Slugger::default();
    let mut title = None;
    let mut headings = Vec::new();
    let mut i = 0;
    while i < events.len() {
        if let Event::Start(Tag::Heading { level, .. }) = &events[i] {
            let end = matching_end(&events, i);
            let text = plain_text(&events[i + 1..end]);
            let id = slugger.slug(&text);
            let level = level_number(*level);
            if level == 1 && title.is_none() {
                title = Some(text);
            } else {
                headings.push(Heading { level, text, id });
            }
            i = end;
        }
        i += 1;
    }
    (title, headings)
}

fn shell_html(code: &str) -> String {
    let mut out = String::new();
    for line in code.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let (body, newline) = match line.strip_suffix('\n') {
                Some(b) => (b, "\n"),
                None => (line, ""),
            };
            out.push_str(&format!(
                "<span class=\"c\">{}</span>{newline}",
                escape_html(body)
            ));
        } else {
            out.push_str(&escape_html(line));
        }
    }
    out
}

fn language_label(lang: &str) -> Option<&str> {
    Some(match lang {
        "" => return None,
        "sh" | "bash" | "shell" | "console" => "Shell",
        "json" => "JSON",
        "toml" => "TOML",
        "rust" | "rs" => "Rust",
        "morrow" | "mr" => "Morrow",
        "yaml" | "yml" => "YAML",
        other => other,
    })
}

fn code_block_html(lang: &str, code: &str) -> String {
    let body = match lang {
        "sh" | "bash" | "shell" | "console" => shell_html(code),
        _ => escape_html(code),
    };
    let class = if lang.is_empty() {
        String::new()
    } else {
        format!(" class=\"language-{}\"", escape_html(lang))
    };
    let label = language_label(lang)
        .map(|l| format!("<span class=\"code-lang\">{}</span>", escape_html(l)))
        .unwrap_or_default();
    format!(
        "<div class=\"code\">{label}<button type=\"button\" class=\"copy\" data-copy hidden>Copy</button>\
         <pre tabindex=\"0\"><code{class}>{body}</code></pre></div>\n"
    )
}

struct State<'r> {
    resolve: &'r mut dyn FnMut(&str) -> Result<Target, String>,
    errors: Vec<String>,
}

impl State<'_> {
    fn link_open(&mut self, dest: &str, title: &str) -> String {
        let target = match (self.resolve)(dest) {
            Ok(t) => t,
            Err(e) => {
                self.errors.push(e);
                Target::Site(dest.to_string())
            }
        };
        let title = if title.is_empty() {
            String::new()
        } else {
            format!(" title=\"{}\"", escape_html(title))
        };
        let class = match target {
            Target::External(_) => " class=\"external\"",
            Target::Site(_) => "",
        };
        format!("<a href=\"{}\"{title}{class}>", escape_html(target.href()))
    }

    /// Rewrite links and images inside a run of events.
    fn rewrite<'a>(&mut self, events: &[Event<'a>]) -> Vec<Event<'a>> {
        let mut out = Vec::with_capacity(events.len());
        for e in events {
            match e {
                Event::Start(Tag::Link {
                    dest_url, title, ..
                }) => {
                    out.push(Event::InlineHtml(self.link_open(dest_url, title).into()));
                }
                Event::End(TagEnd::Link) => out.push(Event::InlineHtml("</a>".into())),
                Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                }) => {
                    let dest = match (self.resolve)(dest_url) {
                        Ok(t) => t.href().to_string(),
                        Err(e) => {
                            self.errors.push(e);
                            dest_url.to_string()
                        }
                    };
                    out.push(Event::Start(Tag::Image {
                        link_type: *link_type,
                        dest_url: CowStr::from(dest),
                        title: title.clone(),
                        id: id.clone(),
                    }));
                }
                other => out.push(other.clone()),
            }
        }
        out
    }
}

/// Render a guide. `resolve` rewrites link targets; any link it rejects is
/// reported, and the whole render fails with every problem listed.
pub fn render(
    markdown: &str,
    resolve: &mut dyn FnMut(&str) -> Result<Target, String>,
) -> Result<Rendered, Vec<String>> {
    let events: Vec<Event> = Parser::new_ext(markdown, options()).collect();
    let mut state = State {
        resolve,
        errors: Vec::new(),
    };
    let mut slugger = Slugger::default();
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    let mut title: Option<String> = None;
    let mut description = String::new();
    let mut headings = Vec::new();
    let mut sections = vec![Section {
        heading: String::new(),
        id: String::new(),
        text: String::new(),
    }];
    let mut text_words = 0usize;
    let mut container_depth = 0usize;
    let mut table_count = 0usize;

    let push_text = |sections: &mut Vec<Section>, words: &mut usize, t: &str| {
        let section = sections.last_mut().expect("at least one section");
        section.text.push_str(t);
        section.text.push(' ');
        *words += t.split_whitespace().count();
    };

    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            Event::Start(Tag::Heading { level, .. }) => {
                let end = matching_end(&events, i);
                let inner = &events[i + 1..end];
                let text = plain_text(inner);
                let id = slugger.slug(&text);
                let level = level_number(*level);
                if level == 1 && title.is_none() {
                    title = Some(text);
                } else {
                    let mut inner_html = String::new();
                    html::push_html(&mut inner_html, state.rewrite(inner).into_iter());
                    let id_attr = escape_html(&id);
                    out.push(Event::Html(
                        format!(
                            "<h{level} id=\"{id_attr}\">{inner_html}<a class=\"anchor\" href=\"#{id_attr}\">\
                             <span class=\"vh\">Link to this section</span></a></h{level}>\n"
                        )
                        .into(),
                    ));
                    sections.push(Section {
                        heading: text.clone(),
                        id: id.clone(),
                        text: String::new(),
                    });
                    text_words += text.split_whitespace().count();
                    headings.push(Heading { level, text, id });
                }
                i = end;
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let end = matching_end(&events, i);
                let code: String = events[i + 1..end]
                    .iter()
                    .filter_map(|e| match e {
                        Event::Text(t) => Some(t.as_ref()),
                        _ => None,
                    })
                    .collect();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                push_text(&mut sections, &mut text_words, &code);
                out.push(Event::Html(code_block_html(&lang, &code).into()));
                i = end;
            }
            Event::Start(Tag::Table(_)) => {
                table_count += 1;
                let heading = sections
                    .last()
                    .map(|s| s.heading.as_str())
                    .unwrap_or_default();
                let label = if heading.is_empty() {
                    format!("Table {table_count}")
                } else {
                    format!("Table: {heading}")
                };
                out.push(Event::Html(
                    format!(
                        "<div class=\"table-scroll\" role=\"region\" tabindex=\"0\" aria-label=\"{}\">\n",
                        escape_html(&label)
                    )
                    .into(),
                ));
                out.push(events[i].clone());
            }
            Event::End(TagEnd::Table) => {
                out.push(events[i].clone());
                out.push(Event::Html("</div>\n".into()));
            }
            Event::Start(Tag::Paragraph)
                if container_depth == 0 && description.is_empty() && title.is_some() =>
            {
                let end = matching_end(&events, i);
                description = truncate_words(&plain_text(&events[i + 1..end]), 180);
                out.push(events[i].clone());
            }
            Event::Start(
                tag @ (Tag::List(_) | Tag::BlockQuote(_) | Tag::FootnoteDefinition(_)),
            ) => {
                let _ = tag;
                container_depth += 1;
                out.push(events[i].clone());
            }
            Event::End(TagEnd::List(_) | TagEnd::BlockQuote(_) | TagEnd::FootnoteDefinition) => {
                container_depth = container_depth.saturating_sub(1);
                out.push(events[i].clone());
            }
            Event::Start(Tag::Link { .. } | Tag::Image { .. }) | Event::End(TagEnd::Link) => {
                out.extend(state.rewrite(&events[i..=i]));
            }
            Event::Text(t) | Event::Code(t) => {
                push_text(&mut sections, &mut text_words, t);
                out.push(events[i].clone());
            }
            Event::SoftBreak | Event::HardBreak => {
                push_text(&mut sections, &mut text_words, " ");
                out.push(events[i].clone());
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableCell) => {
                push_text(&mut sections, &mut text_words, " ");
                out.push(events[i].clone());
            }
            other => out.push(other.clone()),
        }
        i += 1;
    }

    if !state.errors.is_empty() {
        return Err(state.errors);
    }
    let mut body = String::new();
    html::push_html(&mut body, out.into_iter());
    for s in &mut sections {
        s.text = collapse_whitespace(&s.text);
    }
    sections.retain(|s| !(s.id.is_empty() && s.text.is_empty()));
    Ok(Rendered {
        title: title.unwrap_or_default(),
        description,
        html: body,
        headings,
        sections,
        words: text_words,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(dest: &str) -> Result<Target, String> {
        if dest.contains("missing") {
            Err(format!("broken {dest}"))
        } else if dest.starts_with("http") {
            Ok(Target::External(dest.to_string()))
        } else {
            Ok(Target::Site(format!(
                "/docs/{}",
                dest.trim_end_matches(".md")
            )))
        }
    }

    fn render_ok(md: &str) -> Rendered {
        render(md, &mut site).expect("renders")
    }

    #[test]
    fn title_is_lifted_out_and_headings_get_github_anchors() {
        let r = render_ok(
            "# Guide\n\nFirst *words* here.\n\n## Set `up` it\n\n## Set `up` it\n\n### Done!\n",
        );
        assert_eq!(r.title, "Guide");
        assert_eq!(r.description, "First words here.");
        assert!(!r.html.contains("<h1"));
        let ids: Vec<_> = r.headings.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, ["set-up-it", "set-up-it-1", "done"]);
        assert!(r.html.contains(
            "<h2 id=\"set-up-it\">Set <code>up</code> it<a class=\"anchor\" href=\"#set-up-it\">"
        ));
        assert_eq!(
            outline("# Guide\n\n## Set `up` it\n\n## Set `up` it\n\n### Done!\n").1,
            r.headings
        );
    }

    #[test]
    fn links_are_rewritten_and_external_ones_marked() {
        let r = render_ok("# T\n\nSee [sync](sync.md) and [GitHub](https://github.com).\n");
        assert!(r.html.contains("<a href=\"/docs/sync\">sync</a>"));
        assert!(
            r.html
                .contains("<a href=\"https://github.com\" class=\"external\">GitHub</a>")
        );
    }

    #[test]
    fn broken_links_fail_the_render() {
        let errors =
            render("# T\n\n[a](missing.md) [b](other-missing.md)\n", &mut site).unwrap_err();
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn code_blocks_get_copy_buttons_and_escaped_content() {
        let r = render_ok("# T\n\n```sh\n# build it\ncargo build <x>\n```\n");
        assert!(r.html.contains("<span class=\"code-lang\">Shell</span>"));
        assert!(r.html.contains("data-copy hidden>Copy</button>"));
        assert!(
            r.html.contains(
                "<span class=\"c\"># build it</span>\ncargo build &lt;x&gt;\n</code></pre>"
            )
        );
    }

    #[test]
    fn tables_scroll_in_a_labelled_region() {
        let r = render_ok("# T\n\n## Commands\n\n| A | B |\n| --- | ---: |\n| `x` | 1 |\n");
        assert!(r.html.contains("<div class=\"table-scroll\" role=\"region\" tabindex=\"0\" aria-label=\"Table: Commands\">\n<table>"));
        assert!(r.html.contains("<td style=\"text-align: right\">1</td>"));
        assert!(r.html.contains("</table>\n</div>"));
    }

    #[test]
    fn sections_collect_searchable_text() {
        let r = render_ok(
            "# T\n\nIntro text.\n\n## One\n\n- alpha\n- beta\n\n```sh\nlitze demo\n```\n",
        );
        assert_eq!(r.sections.len(), 2);
        assert_eq!(r.sections[0].text, "Intro text.");
        assert_eq!(r.sections[1].id, "one");
        assert_eq!(r.sections[1].text, "alpha beta litze demo");
    }
}
