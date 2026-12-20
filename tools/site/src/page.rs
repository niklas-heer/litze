//! HTML templates for the documentation pages.

use crate::links::doc_url;
use crate::markdown::{Heading, Rendered};
use crate::text::escape_html as e;

/// One guide as it appears in navigation.
#[derive(Clone, Debug)]
pub struct NavItem {
    pub stem: String,
    pub label: String,
    pub title: String,
    pub description: String,
    pub minutes: usize,
}

/// A titled group of guides in the sidebar and on the index.
#[derive(Clone, Debug)]
pub struct NavGroup {
    pub name: String,
    pub blurb: String,
    pub swatch: &'static str,
    pub items: Vec<NavItem>,
}

/// A file in `docs/` that is not Markdown.
#[derive(Clone, Debug)]
pub struct DataFile {
    pub name: String,
    pub bytes: u64,
    /// Stems of the guides that link to it.
    pub cited_by: Vec<String>,
}

/// Settings shared by every page.
pub struct Site<'a> {
    pub origin: &'a str,
    pub repository: &'a str,
    pub branch: &'a str,
    pub css_href: &'a str,
    pub js_href: &'a str,
    pub groups: &'a [NavGroup],
}

impl Site<'_> {
    fn source_url(&self, path: &str) -> String {
        format!("{}/blob/{}/{path}", self.repository, self.branch)
    }

    fn item(&self, stem: &str) -> Option<(&NavGroup, &NavItem)> {
        self.groups
            .iter()
            .find_map(|g| g.items.iter().find(|i| i.stem == stem).map(|i| (g, i)))
    }

    fn head(&self, title: &str, description: &str, path: &str, kind: &str) -> String {
        let metadata = if path == "/404.html" {
            r#"<meta name="robots" content="noindex" />"#.to_owned()
        } else {
            let url = e(&format!("{}{path}", self.origin));
            format!(
                r#"<link rel="canonical" href="{url}" />
    <meta property="og:url" content="{url}" />"#
            )
        };
        format!(
            r##"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>{title}</title>
    <meta name="description" content="{description}" />
    {metadata}
    <meta property="og:type" content="{kind}" />
    <meta property="og:site_name" content="Litze" />
    <meta property="og:title" content="{title}" />
    <meta property="og:description" content="{description}" />
    <meta property="og:image" content="{origin}/preview.png" />
    <meta name="theme-color" content="#fcf9ef" />
    <link rel="icon" href="/mark.svg" />
    <link rel="preload" href="/bricolage-grotesque.woff2" as="font" type="font/woff2" crossorigin />
    <link rel="stylesheet" href="{css}" />
    <script defer src="{js}"></script>
  </head>
"##,
            title = e(title),
            description = e(description),
            kind = kind,
            origin = e(self.origin),
            css = e(self.css_href),
            js = e(self.js_href),
        )
    }

    fn top(&self, search: bool) -> String {
        let search = if search {
            search_form("doc-search", "Search the docs", false)
        } else {
            String::new()
        };
        format!(
            r##"  <body>
    <a class="skip" href="#main">Skip to content</a>
    <header class="top">
      <div class="top-in">
        <a class="brand" href="/"><img src="/mark.svg" width="36" height="36" alt="" />Litze</a>
        <a class="section-name" href="/docs/">Docs</a>
        {search}
        <nav class="top-nav" aria-label="Site">
          <a href="/#demo">Demo</a>
          <a class="repo" href="{repo}">GitHub <span aria-hidden="true">↗</span></a>
        </nav>
      </div>
    </header>
"##,
            repo = e(self.repository),
        )
    }

    fn footer(&self) -> String {
        format!(
            r##"    <footer class="foot">
      <div class="foot-in">
        <a class="brand small" href="/"><img src="/mark.svg" width="24" height="24" alt="" />Litze</a>
        <nav aria-label="Footer">
          <a href="/docs/">Docs</a>
          <a href="{repo}">Source</a>
          <a href="{repo}/tree/{branch}/decisions">Decisions</a>
          <a href="{repo}/blob/{branch}/LICENSE">MIT license</a>
        </nav>
      </div>
    </footer>
    <div class="toast" role="status" aria-live="polite"></div>
  </body>
</html>
"##,
            repo = e(self.repository),
            branch = e(self.branch),
        )
    }

    fn nav_list(&self, current: Option<&str>) -> String {
        let mut s = String::new();
        for g in self.groups {
            s.push_str(&format!(
                "<div class=\"nav-group\"><p class=\"nav-title\"><span class=\"swatch\" style=\"--swatch:var(--{})\"></span>{}</p><ul>",
                g.swatch,
                e(&g.name)
            ));
            for item in &g.items {
                let cur = if current == Some(item.stem.as_str()) {
                    " aria-current=\"page\""
                } else {
                    ""
                };
                s.push_str(&format!(
                    "<li><a href=\"{}\"{cur}>{}</a></li>",
                    doc_url(&item.stem),
                    e(&item.label)
                ));
            }
            s.push_str("</ul></div>");
        }
        s.push_str("<div class=\"nav-group\"><p class=\"nav-title\"><span class=\"swatch\" style=\"--swatch:var(--rule)\"></span>Source</p><ul>");
        s.push_str(&format!(
            "<li><a class=\"external\" href=\"{0}/blob/{1}/README.md\">README</a></li><li><a class=\"external\" href=\"{0}/tree/{1}/decisions\">Decision records</a></li></ul></div>",
            e(self.repository),
            e(self.branch)
        ));
        s
    }

    /// A rendered guide.
    pub fn doc_page(&self, stem: &str, doc: &Rendered) -> String {
        let path = doc_url(stem);
        let (group, item) = self.item(stem).expect("every guide is in a group");
        let flat: Vec<&NavItem> = self.groups.iter().flat_map(|g| g.items.iter()).collect();
        let pos = flat.iter().position(|i| i.stem == stem).unwrap_or(0);
        let prev = pos.checked_sub(1).and_then(|p| flat.get(p));
        let next = flat.get(pos + 1);
        let source = self.source_url(&format!("docs/{stem}.md"));
        let toc = toc_list(&doc.headings);
        let has_toc = !doc.headings.is_empty();

        let mut s = self.head(
            &format!("{} · Litze docs", doc.title),
            &doc.description,
            &path,
            "article",
        );
        s.push_str(&self.top(true));
        s.push_str(&format!(
            r##"    <div class="mobile-nav"><details><summary>Browse the docs</summary><nav aria-label="Documentation">{nav}</nav></details></div>
    <div class="layout">
      <aside class="sidebar"><nav aria-label="Documentation">{nav}</nav></aside>
      <main id="main">
        <article class="doc">
          <header class="doc-head">
            <p class="eyebrow"><span class="swatch" style="--swatch:var(--{swatch})"></span><a href="/docs/">Docs</a><span aria-hidden="true">/</span>{group}</p>
            <h1>{title}</h1>
            <p class="meta"><span>{minutes} min read</span><a class="external" href="{source}">View source</a></p>
          </header>
"##,
            nav = self.nav_list(Some(stem)),
            swatch = group.swatch,
            group = e(&group.name),
            title = e(&doc.title),
            minutes = item.minutes,
            source = e(&source),
        ));
        if has_toc {
            s.push_str(&format!(
                "          <details class=\"toc-inline\"><summary>On this page</summary><nav aria-label=\"On this page\">{toc}</nav></details>\n"
            ));
        }
        s.push_str("          <div class=\"prose\">\n");
        s.push_str(&doc.html);
        s.push_str("          </div>\n        </article>\n        <nav class=\"pager\" aria-label=\"Previous and next guide\">\n");
        match prev {
            Some(p) => s.push_str(&format!(
                "          <a class=\"prev\" href=\"{}\" rel=\"prev\"><small>Previous</small><span>{}</span></a>\n",
                doc_url(&p.stem),
                e(&p.label)
            )),
            None => s.push_str("          <span></span>\n"),
        }
        if let Some(n) = next {
            s.push_str(&format!(
                "          <a class=\"next\" href=\"{}\" rel=\"next\"><small>Next</small><span>{}</span></a>\n",
                doc_url(&n.stem),
                e(&n.label)
            ));
        }
        s.push_str(&format!(
            "        </nav>\n        <p class=\"edit\">Found a problem? <a class=\"external\" href=\"{}\">Edit this page on GitHub</a></p>\n      </main>\n",
            e(&format!("{}/edit/{}/docs/{stem}.md", self.repository, self.branch))
        ));
        if has_toc {
            s.push_str(&format!(
                "      <aside class=\"toc\"><nav aria-label=\"On this page\"><p class=\"nav-title\">On this page</p>{toc}<a class=\"to-top\" href=\"#main\">Back to top ↑</a></nav></aside>\n"
            ));
        }
        s.push_str("    </div>\n");
        s.push_str(&self.footer());
        s
    }

    /// The curated entry point at `/docs/`.
    pub fn index_page(&self, data: &[DataFile]) -> String {
        let mut s = self.head(
            "Litze documentation",
            "Use Litze to test edits from people and coding agents together. Explore the command reference, guides and benchmarks.",
            "/docs/",
            "website",
        );
        s.push_str(&self.top(false));
        s.push_str(
            r##"    <main id="main" class="index">
      <section class="index-hero">
        <p class="eyebrow"><span class="swatch" style="--swatch:var(--red)"></span>Documentation</p>
        <h1>Work with <em>coding agents</em>.</h1>
        <p class="lede">Give each agent a directory. Try the search API and panel together, borrow an icon from another project and keep the version you reviewed.</p>
"##,
        );
        s.push_str(&search_form(
            "doc-search",
            "Search guides and sections",
            true,
        ));
        s.push_str("      </section>\n");
        s.push_str("      <p class=\"filter-empty\" hidden>No guide matches that filter. Try fewer words.</p>\n");
        for g in self.groups {
            s.push_str(&format!(
                "      <section class=\"group\" data-group>\n        <div class=\"group-head\"><h2><span class=\"swatch\" style=\"--swatch:var(--{})\"></span>{}</h2><p>{}</p></div>\n        <ul class=\"cards\">\n",
                g.swatch,
                e(&g.name),
                e(&g.blurb)
            ));
            for item in &g.items {
                let title_line = if item.title != item.label {
                    format!("<span class=\"card-sub\">{}</span>", e(&item.title))
                } else {
                    String::new()
                };
                s.push_str(&format!(
                    "          <li class=\"card\"><a href=\"{url}\"><span class=\"card-title\">{label}</span>{title_line}<span class=\"card-desc\">{desc}</span><small>{min} min read</small></a></li>\n",
                    url = doc_url(&item.stem),
                    label = e(&item.label),
                    desc = e(&item.description),
                    min = item.minutes,
                ));
            }
            s.push_str("        </ul>\n      </section>\n");
        }
        if !data.is_empty() {
            s.push_str("      <section class=\"group\">\n        <div class=\"group-head\"><h2><span class=\"swatch\" style=\"--swatch:var(--ink)\"></span>Raw measurements</h2><p>The individual runs behind the published numbers, one record per line.</p></div>\n        <ul class=\"data\">\n");
            for d in data {
                let cited: Vec<String> = d
                    .cited_by
                    .iter()
                    .filter_map(|stem| self.item(stem))
                    .map(|(_, i)| format!("<a href=\"{}\">{}</a>", doc_url(&i.stem), e(&i.label)))
                    .collect();
                let cited = if cited.is_empty() {
                    String::new()
                } else {
                    format!("<span>Used in {}</span>", cited.join(", "))
                };
                s.push_str(&format!(
                    "          <li><a class=\"data-name\" href=\"/docs/{0}\"><code>{1}</code></a><small>{2}</small>{cited}</li>\n",
                    crate::text::encode_path(&d.name),
                    e(&d.name),
                    human_size(d.bytes)
                ));
            }
            s.push_str("        </ul>\n      </section>\n");
        }
        s.push_str(&format!(
            "      <section class=\"group source\">\n        <div class=\"group-head\"><h2><span class=\"swatch\" style=\"--swatch:var(--rule)\"></span>Source</h2><p>Read the code, the decisions behind it and the getting-started README on GitHub.</p></div>\n        <p class=\"source-links\"><a class=\"button\" href=\"{0}/blob/{1}/README.md\">README <span aria-hidden=\"true\">↗</span></a><a class=\"text-link\" href=\"{0}/tree/{1}/decisions\">Decision records ↗</a><a class=\"text-link\" href=\"{0}\">Repository ↗</a></p>\n      </section>\n    </main>\n",
            e(self.repository),
            e(self.branch)
        ));
        s.push_str(&self.footer());
        s
    }

    /// The page Cloudflare serves for unknown paths.
    pub fn not_found_page(&self) -> String {
        let mut s = self.head(
            "Page not found · Litze",
            "This page does not exist.",
            "/404.html",
            "website",
        );
        s.push_str(&self.top(true));
        s.push_str(
            r##"    <main id="main" class="index not-found">
      <section class="index-hero">
        <p class="eyebrow"><span class="swatch" style="--swatch:var(--gold)"></span>404</p>
        <h1>Page <em>not found</em>.</h1>
        <p class="lede">Search the guides or try the interactive example on the homepage.</p>
        <p class="source-links"><a class="button" href="/docs/">Browse the docs <span aria-hidden="true">→</span></a><a class="text-link" href="/">Home</a></p>
      </section>
    </main>
"##,
        );
        s.push_str(&self.footer());
        s
    }
}

fn search_form(id: &str, label: &str, large: bool) -> String {
    let class = if large { "search large" } else { "search" };
    let hint = if large {
        ""
    } else {
        "<kbd aria-hidden=\"true\">/</kbd>"
    };
    format!(
        r##"<form class="{class}" role="search" action="/docs/" method="get" data-search>
          <label class="vh" for="{id}">{label}</label>
          <input id="{id}" name="q" type="search" placeholder="{label}…" autocomplete="off" spellcheck="false"
            role="combobox" aria-autocomplete="list" aria-expanded="false" aria-controls="{id}-results" />{hint}
          <ul id="{id}-results" class="results" role="listbox" aria-label="Search results" hidden></ul>
        </form>
"##,
        label = e(label),
    )
}

fn toc_list(headings: &[Heading]) -> String {
    let mut s = String::from("<ol>");
    let mut open_sub = false;
    let top = headings.iter().map(|h| h.level).min().unwrap_or(2);
    for h in headings.iter().filter(|h| h.level <= top + 1) {
        let link = format!("<a href=\"#{}\">{}</a>", e(&h.id), e(&h.text));
        if h.level == top {
            if open_sub {
                s.push_str("</ol></li>");
                open_sub = false;
            } else if s.ends_with("</a>") {
                s.push_str("</li>");
            }
            s.push_str(&format!("<li>{link}"));
        } else {
            if !open_sub {
                if !s.ends_with("</a>") {
                    s.push_str("<li>");
                }
                s.push_str("<ol>");
                open_sub = true;
            }
            s.push_str(&format!("<li>{link}</li>"));
        }
    }
    if open_sub {
        s.push_str("</ol></li>");
    } else if s.ends_with("</a>") {
        s.push_str("</li>");
    }
    s.push_str("</ol>");
    s
}

fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(level: u8, id: &str) -> Heading {
        Heading {
            level,
            text: id.to_uppercase(),
            id: id.to_string(),
        }
    }

    #[test]
    fn toc_nests_third_level_headings() {
        let toc = toc_list(&[h(2, "a"), h(3, "b"), h(3, "c"), h(2, "d"), h(4, "skip")]);
        assert_eq!(
            toc,
            "<ol><li><a href=\"#a\">A</a><ol><li><a href=\"#b\">B</a></li><li><a href=\"#c\">C</a></li></ol></li><li><a href=\"#d\">D</a></li></ol>"
        );
    }

    #[test]
    fn toc_handles_a_leading_subheading() {
        let toc = toc_list(&[h(3, "x"), h(2, "a")]);
        assert_eq!(
            toc,
            "<ol><li><ol><li><a href=\"#x\">X</a></li></ol></li><li><a href=\"#a\">A</a></li></ol>"
        );
    }

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(human_size(900), "900 B");
        assert_eq!(human_size(15_023), "14.7 KiB");
    }
}
