//! Build whole sites and check every page they produce.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use litze_site::{Options, build};

fn temp_dir(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "litze-site-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(root: &Path, rel: &str, contents: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A tiny repository with two guides, a data file and source files.
fn fixture() -> PathBuf {
    let root = temp_dir("fixture");
    for asset in [
        "bricolage-grotesque.woff2",
        "mark.svg",
        "litze.png",
        "preview.png",
        "desktop.png",
        "style.css",
        "demo.js",
        "braid.svg",
        "bricolage-grotesque-LICENSE.txt",
    ] {
        put(&root, &format!("site/{asset}"), "x");
    }
    put(
        &root,
        "site/index.html",
        "<!doctype html><title>Home</title><h1 id=\"demo\">Home</h1>",
    );
    put(&root, "site/_headers", "/\n  X-Frame-Options: DENY");
    put(&root, "README.md", "# Readme\n");
    put(&root, "src/lib.rs", "");
    put(&root, "docs/runs.jsonl", "{\"a\":1}\n");
    put(
        &root,
        "docs/cli.md",
        "# Command line\n\nUse it with [sync](sync.md#try-it-twice), [runs](runs.jsonl) and the [code](../src/lib.rs).\n\n\
         ## Try it twice\n\n```sh\nlitze demo\n```\n\n## Try it twice\n\n| A | B |\n| - | - |\n| 1 | [here](#try-it-twice-1) |\n",
    );
    put(
        &root,
        "docs/sync.md",
        "# Sync\n\nSee the [README](../README.md).\n\n## Try it twice\n\nText.\n",
    );
    put(&root, "docs/extra.md", "# Extra notes\n\nUngrouped.\n");
    root
}

/// Every `attr="..."` value in an HTML document.
fn attributes<'a>(html: &'a str, attr: &str) -> Vec<&'a str> {
    let needle = format!(" {attr}=\"");
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find(&needle) {
        rest = &rest[i + needle.len()..];
        let end = rest.find('"').expect("closed attribute");
        out.push(&rest[..end]);
        rest = &rest[end..];
    }
    out
}

fn html_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            html_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "html") {
            out.push(path);
        }
    }
}

/// Follow every site-relative link and fragment in the generated pages.
fn check_links(out: &Path) -> usize {
    let mut pages = Vec::new();
    html_files(out, &mut pages);
    let mut ids: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for page in &pages {
        let html = fs::read_to_string(page).unwrap();
        ids.insert(
            page.clone(),
            attributes(&html, "id")
                .into_iter()
                .map(String::from)
                .collect(),
        );
    }
    let mut checked = 0;
    for page in &pages {
        let html = fs::read_to_string(page).unwrap();
        assert_eq!(
            html.matches("<h1").count(),
            1,
            "{} has one h1",
            page.display()
        );
        for link in attributes(&html, "href")
            .into_iter()
            .chain(attributes(&html, "src"))
        {
            if link.starts_with("https://") || link.starts_with("http://") {
                continue;
            }
            let (path, fragment) = link.split_once('#').unwrap_or((link, ""));
            let path = path.split('?').next().unwrap();
            let target = if path.is_empty() || path == "./" {
                page.clone()
            } else {
                let mut file = if let Some(rel) = path.strip_prefix('/') {
                    out.join(rel)
                } else {
                    page.parent().unwrap().join(path)
                };
                if path.ends_with('/') {
                    file = file.join("index.html");
                }
                assert!(
                    file.is_file(),
                    "{link} in {} resolves to {}",
                    page.display(),
                    file.display()
                );
                file
            };
            if let (false, Some(known)) = (fragment.is_empty(), ids.get(&target)) {
                assert!(
                    known.iter().any(|i| i == fragment),
                    "#{fragment} missing for {link} in {}",
                    page.display()
                );
            }
            checked += 1;
        }
    }
    checked
}

#[test]
fn builds_a_fixture_site_with_working_links() {
    let root = fixture();
    let out = root.join("scratch/site");
    let report = build(&Options {
        root: root.clone(),
        out: out.clone(),
    })
    .expect("builds");
    assert_eq!(
        report.pages,
        ["/docs/", "/docs/cli/", "/docs/sync/", "/docs/extra/"]
    );
    assert_eq!(report.data_files, ["/docs/runs.jsonl"]);

    let cli = fs::read_to_string(out.join("docs/cli/index.html")).unwrap();
    assert!(cli.contains("<link rel=\"canonical\" href=\"https://litze.nheer.io/docs/cli/\" />"));
    assert!(cli.contains("<a href=\"/docs/sync/#try-it-twice\">sync</a>"));
    assert!(cli.contains("<a href=\"/docs/runs.jsonl\">runs</a>"));
    assert!(cli.contains(
        "href=\"https://github.com/niklas-heer/litze/blob/main/src/lib.rs\" class=\"external\""
    ));
    assert!(cli.contains("<h2 id=\"try-it-twice-1\">"));
    assert!(cli.contains("<a href=\"#try-it-twice-1\">here</a>"));
    assert!(cli.contains("aria-current=\"page\""));
    assert!(cli.contains("rel=\"next\""));
    let sync = fs::read_to_string(out.join("docs/sync/index.html")).unwrap();
    assert!(sync.contains("https://github.com/niklas-heer/litze/blob/main/README.md"));

    let index = fs::read_to_string(out.join("docs/index.html")).unwrap();
    assert!(
        index.contains("More guides"),
        "ungrouped guides are still listed"
    );
    assert!(index.contains("Used in <a href=\"/docs/cli/\">"));
    let search = fs::read_to_string(out.join("docs/search.json")).unwrap();
    assert!(search.contains("\"a\":\"try-it-twice-1\""));
    assert!(search.contains("litze demo"));

    assert_eq!(
        fs::read_to_string(out.join("index.html")).unwrap(),
        "<!doctype html><title>Home</title><h1 id=\"demo\">Home</h1>"
    );
    let headers = fs::read_to_string(out.join("_headers")).unwrap();
    assert!(headers.starts_with("/\n  X-Frame-Options: DENY\n# Generated by tools/site."));
    assert!(headers.contains("/docs/runs.jsonl\n  Content-Type: text/plain"));
    assert!(out.join("404.html").is_file() && out.join("sitemap.xml").is_file());
    assert!(check_links(&out) > 50);

    // A second build replaces the first.
    fs::write(out.join("stale.txt"), "old").unwrap();
    build(&Options {
        root: root.clone(),
        out: out.clone(),
    })
    .expect("rebuilds");
    assert!(!out.join("stale.txt").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn reports_every_broken_link_and_writes_nothing() {
    let root = fixture();
    put(
        &root,
        "docs/bad.md",
        "# Bad\n\n[a](nope.md) [b](sync.md#nope) [c](../missing.rs)\n",
    );
    let out = root.join("scratch/site");
    let errors = build(&Options {
        root: root.clone(),
        out: out.clone(),
    })
    .unwrap_err();
    assert_eq!(errors.len(), 3, "{errors:#?}");
    assert!(errors.iter().all(|e| e.starts_with("docs/bad.md: ")));
    assert!(!out.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn refuses_to_replace_an_unrelated_directory() {
    let root = fixture();
    let out = temp_dir("precious");
    fs::write(out.join("keep.txt"), "mine").unwrap();
    assert!(
        build(&Options {
            root: root.clone(),
            out: out.clone()
        })
        .is_err()
    );
    assert!(out.join("keep.txt").exists());
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

/// The real documentation builds, and every generated link resolves.
#[test]
fn builds_the_repository_docs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = temp_dir("repository");
    let _ = fs::remove_dir(&out);
    let report = build(&Options {
        root,
        out: out.clone(),
    })
    .unwrap_or_else(|e| panic!("{e:#?}"));
    assert!(report.pages.iter().any(|p| p == "/docs/cli/"));
    assert!(out.join("index.html").is_file(), "homepage copied");
    assert!(report.pages.iter().any(|p| p == "/docs/desktop/"));
    assert_eq!(
        fs::read(out.join("desktop.png")).unwrap(),
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../site/desktop.png")).unwrap()
    );
    assert!(check_links(&out) > 500);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn keep_other_scratch_data_and_local_files_private() {
    let root = fixture();
    let out = root.join("scratch/site");
    put(&root, "scratch/site/docs/search.json", "{}");
    put(&root, "scratch/site/notes", "keep");
    let opts = Options {
        root: root.clone(),
        out: out.clone(),
    };
    assert!(build(&opts).is_err());
    assert!(out.join("notes").exists());
    fs::remove_dir_all(&out).unwrap();
    put(&root, "site/local.js", "scratch");
    put(&root, "docs/debug.log", "scratch");
    #[cfg(unix)]
    std::os::unix::fs::symlink("debug.log", root.join("docs/debug.csv")).unwrap();
    build(&opts).unwrap();
    assert!(!out.join("local.js").exists());
    assert!(!out.join("docs/debug.log").exists());
    assert!(!out.join("docs/debug.csv").exists());
    fs::remove_dir_all(root).unwrap();
}
