use percent_encoding::percent_decode_str;
use reqwest::Url;
use scraper::{Html, Selector};

use crate::page::{CHAT_FEATURE, FEATURES_META, NAVIGATION_ATTRIBUTE, UPLOAD_FEATURE};

/// One file or directory linked from a directory listing page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub url: Url,
    pub is_dir: bool,
}

/// A parsed directory page: its entries and what the share offers besides downloads.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    pub upload: bool,
    pub chat: bool,
}

/// Collects the direct children of `page_url` linked from its HTML.
///
/// Works with any page that links its entries relative to the directory,
/// such as OnionShare, this program's server, nginx, Apache or `python -m http.server`.
pub fn parse(page_url: &Url, html: &str) -> Listing {
    let base = as_directory(page_url);
    let document = Html::parse_document(html);
    let selector = Selector::parse("a[href]").expect("selector is valid");
    let mut entries: Vec<Entry> = Vec::new();
    for link in document.select(&selector) {
        if link.value().attr(NAVIGATION_ATTRIBUTE).is_some() {
            continue;
        }
        let Some(href) = link.value().attr("href") else {
            continue;
        };
        let Ok(url) = base.join(href) else { continue };
        let Some(entry) = child_entry(&base, url) else {
            continue;
        };
        if !entries.iter().any(|known| known.url == entry.url) {
            entries.push(entry);
        }
    }
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.cmp(&right.name))
    });
    let features = features(&document);
    Listing {
        entries,
        upload: features.contains(&UPLOAD_FEATURE.to_owned()),
        chat: features.contains(&CHAT_FEATURE.to_owned()),
    }
}

/// Only this program's server announces features; other servers offer none.
fn features(document: &Html) -> Vec<String> {
    let selector =
        Selector::parse(&format!("meta[name=\"{FEATURES_META}\"]")).expect("selector is valid");
    document
        .select(&selector)
        .filter_map(|meta| meta.value().attr("content"))
        .flat_map(|content| {
            content
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The same URL with a path that ends in a slash, so relative links resolve below it.
pub fn as_directory(url: &Url) -> Url {
    let mut directory = url.clone();
    directory.set_query(None);
    directory.set_fragment(None);
    if !directory.path().ends_with('/') {
        let path = format!("{}/", directory.path());
        directory.set_path(&path);
    }
    directory
}

fn child_entry(base: &Url, mut url: Url) -> Option<Entry> {
    // Query links are sort orders or actions, not entries
    if url.query().is_some() || url.origin() != base.origin() {
        return None;
    }
    url.set_fragment(None);
    let remainder = url.path().strip_prefix(base.path())?;
    let is_dir = remainder.ends_with('/');
    let segment = remainder.strip_suffix('/').unwrap_or(remainder);
    if segment.is_empty() || segment.contains('/') {
        return None;
    }
    let name = percent_decode_str(segment).decode_utf8_lossy().into_owned();
    if name == "." || name == ".." {
        return None;
    }
    Some(Entry { name, url, is_dir })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{self, LocalEntry};
    use std::ffi::OsString;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn parses_python_http_server_style() {
        let html = r#"<ul><li><a href="docs/">docs/</a></li>
            <li><a href="b%20c.txt">b c.txt</a></li><li><a href="a.txt">a.txt</a></li></ul>"#;
        let entries = parse(&url("http://example.onion/share"), html).entries;
        let names: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.is_dir))
            .collect();
        assert_eq!(
            names,
            [("docs", true), ("a.txt", false), ("b c.txt", false)]
        );
        assert_eq!(
            entries[2].url.as_str(),
            "http://example.onion/share/b%20c.txt"
        );
    }

    #[test]
    fn ignores_parent_sorting_foreign_and_deeper_links() {
        let html = r#"<a href="../">..</a><a href="?C=N;O=D">Name</a>
            <a href="http://other.example/x">x</a><a href="/">home</a>
            <a href="sub/deeper.txt">deep</a><a href="/share/abs.txt">abs</a>
            <a href="abs.txt#top">again</a><a href="./">self</a>"#;
        let entries = parse(&url("http://example.onion/share/"), html).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "abs.txt");
    }

    #[test]
    fn reads_listing_from_own_server() {
        let local = [
            LocalEntry {
                name: OsString::from("Ordner & Co"),
                is_dir: true,
                size: 0,
            },
            LocalEntry {
                name: OsString::from("ä ö.txt"),
                is_dir: false,
                size: 3,
            },
        ];
        let features = page::Features {
            upload: true,
            chat: true,
        };
        let html = page::render("/sub", false, &local, features);
        let listing = parse(&url("http://example.onion/sub/"), &html);
        assert!(listing.upload && listing.chat);
        let entries = listing.entries;
        let names: Vec<_> = entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.is_dir))
            .collect();
        assert_eq!(names, [("Ordner & Co", true), ("ä ö.txt", false)]);
    }

    #[test]
    fn other_servers_offer_no_features() {
        let listing = parse(&url("http://example.org/"), "<a href=\"a.txt\">a</a>");
        assert!(!listing.upload && !listing.chat);
        assert_eq!(listing.entries.len(), 1);
    }
}
