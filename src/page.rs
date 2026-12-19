use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_encode};

/// Characters left readable in links; everything else is percent-encoded.
const LINK_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const SIZE_STEP: f64 = 1000.0;
const SIZE_UNITS: [&str; 4] = ["kB", "MB", "GB", "TB"];

const STYLE: &str = "body{font-family:sans-serif;max-width:50rem;margin:2rem auto;padding:0 1rem}\
table{width:100%;border-collapse:collapse}td{padding:.4rem;border-bottom:1px solid #ccc}\
td:last-child{text-align:right;white-space:nowrap}";

pub struct LocalEntry {
    pub name: OsString,
    pub is_dir: bool,
    pub size: u64,
}

/// Marks pages of this server, so clients know which features the share offers.
pub const FEATURES_META: &str = "onionshare-features";
pub const UPLOAD_FEATURE: &str = "upload";
pub const CHAT_FEATURE: &str = "chat";
/// Links with this attribute are navigation of the page, not directory entries.
pub const NAVIGATION_ATTRIBUTE: &str = "data-onionshare";
const CHAT_RECENT_MESSAGES: usize = 50;

#[derive(Clone, Copy, Default)]
pub struct Features {
    pub upload: bool,
    pub chat: bool,
}

pub fn render(title: &str, is_root: bool, entries: &[LocalEntry], features: Features) -> String {
    let mut rows = String::new();
    if !is_root {
        rows.push_str("<tr><td><a href=\"../\">..</a></td><td></td></tr>");
    }
    for entry in entries {
        rows.push_str(&render_row(entry));
    }
    if entries.is_empty() {
        rows.push_str("<tr><td>No files</td><td></td></tr>");
    }
    let mut names = Vec::new();
    let mut extras = String::new();
    if features.chat {
        names.push(CHAT_FEATURE);
        extras.push_str(&format!(
            "<p><a {NAVIGATION_ATTRIBUTE} href=\"{}\">Open the chat</a></p>",
            crate::chat_protocol::CHAT_PATH
        ));
    }
    if features.upload {
        names.push(UPLOAD_FEATURE);
        extras.push_str(
            "<form method=\"post\" enctype=\"multipart/form-data\" action=\"./\">\
<input type=\"file\" name=\"file\" multiple required> <button>Upload</button></form>",
        );
    }
    let title = escape_html(title);
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width\">\
<meta name=\"{FEATURES_META}\" content=\"{}\"><title>{title}</title>\
<style>{STYLE}</style></head><body><h1>{title}</h1>{extras}<table>{rows}</table></body></html>",
        names.join(" ")
    )
}

/// The chat for browsers; works without JavaScript and updates live with it.
pub fn render_chat(
    messages: &[crate::chat_protocol::ChatMessage],
    latest_id: u64,
    nick: &str,
) -> String {
    let skip = messages.len().saturating_sub(CHAT_RECENT_MESSAGES);
    let lines: String = messages
        .iter()
        .skip(skip)
        .map(|message| {
            format!(
                "<li><b>{}</b>: {}</li>",
                escape_html(&message.nick),
                escape_html(&message.text)
            )
        })
        .collect();
    let nick_query = percent_encoding::utf8_percent_encode(nick, NON_ALPHANUMERIC);
    let nick = escape_html(nick);
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width\"><title>Chat</title>\
<style>{STYLE}ul{{list-style:none;padding:0}}li{{padding:.2rem 0}}</style></head><body>\
<h1>Chat</h1><p>Nothing is stored. <a href=\"/\">Back to the files</a> · \
<a href=\"./?nick={nick_query}\">Refresh</a></p>\
<ul id=\"log\" data-last=\"{latest_id}\">{lines}</ul>\
<form id=\"chat\" method=\"post\" action=\"send\">\
<input name=\"nick\" value=\"{nick}\" placeholder=\"Name\" maxlength=\"32\" size=\"10\"> \
<input name=\"text\" placeholder=\"Message\" maxlength=\"1000\" size=\"40\" autofocus required> \
<button>Send</button></form><script src=\"chat.js\"></script></body></html>"
    )
}

fn render_row(entry: &LocalEntry) -> String {
    let encoded: String = percent_encode(entry.name.as_bytes(), LINK_ENCODE_SET).collect();
    let suffix = if entry.is_dir { "/" } else { "" };
    let size = if entry.is_dir {
        String::new()
    } else {
        format_size(entry.size)
    };
    let name = escape_html(&entry.name.to_string_lossy());
    format!("<tr><td><a href=\"./{encoded}{suffix}\">{name}{suffix}</a></td><td>{size}</td></tr>")
}

pub fn format_size(size: u64) -> String {
    if (size as f64) < SIZE_STEP {
        return format!("{size} B");
    }
    let mut value = size as f64 / SIZE_STEP;
    for unit in SIZE_UNITS {
        if value < SIZE_STEP {
            return format!("{value:.1} {unit}");
        }
        value /= SIZE_STEP;
    }
    format!(
        "{:.1} {}",
        value * SIZE_STEP,
        SIZE_UNITS[SIZE_UNITS.len() - 1]
    )
}

fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_names_and_encodes_links() {
        let entries = [LocalEntry {
            name: OsString::from("<a b>.txt"),
            is_dir: false,
            size: 1500,
        }];
        let html = render("/", true, &entries, Features::default());
        assert!(html.contains("href=\"./%3Ca%20b%3E.txt\""));
        assert!(html.contains("&lt;a b&gt;.txt"));
        assert!(html.contains("1.5 kB"));
        assert!(!html.contains("href=\"../\""));
        assert!(!html.contains("<form"));
    }

    #[test]
    fn features_add_meta_chat_link_and_upload_form() {
        let features = Features {
            upload: true,
            chat: true,
        };
        let html = render("/", true, &[], features);
        assert!(html.contains("content=\"chat upload\""));
        assert!(html.contains("multipart/form-data"));
        assert!(html.contains("data-onionshare href=\"/.chat/\""));
    }

    #[test]
    fn chat_page_escapes_messages() {
        let message = crate::chat_protocol::ChatMessage {
            id: 1,
            nick: "<b>".to_owned(),
            text: "<script>".to_owned(),
        };
        let html = render_chat(&[message], 1, "me\"");
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("value=\"me&quot;\""));
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1_000_000), "1.0 MB");
        assert_eq!(format_size(2_000_000_000_000_000), "2000.0 TB");
    }
}
