use std::fs;
use std::net::TcpListener;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::{Router, middleware};
use percent_encoding::percent_decode_str;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::chat_room::ChatRoom;
use crate::keyshare::KeyshareDesk;
use crate::page::{self, Features, LocalEntry};
use crate::password_guard::{self, PasswordGuard};
use crate::{chat_server, upload};

// Downloaded files stay sandboxed, so an uploaded HTML file cannot script this origin
const FILE_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox";
const LISTING_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox allow-forms";

/// What one share serves; cloned into every request.
#[derive(Clone)]
pub struct ServerState {
    pub root: Arc<PathBuf>,
    pub upload: bool,
    pub chat: Option<Arc<ChatRoom>>,
    pub password: Option<Arc<PasswordGuard>>,
    /// Present with the chat: keyshares are offered there
    pub keyshare: Option<Arc<KeyshareDesk>>,
}

impl ServerState {
    fn features(&self) -> Features {
        Features {
            upload: self.upload,
            chat: self.chat.is_some(),
        }
    }
}

/// Serves the share on `listener` until `shutdown` completes.
pub async fn serve(
    listener: TcpListener,
    state: ServerState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let mut app = Router::new();
    if state.chat.is_some() {
        app = app.merge(chat_server::routes());
    }
    // Uploads are streamed to disk, so they need no size limit in memory
    let app = app
        .fallback(handle)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            password_guard::require_password,
        ))
        .layer(DefaultBodyLimit::disable())
        .with_state(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

pub fn add_security_headers(response: &mut Response, policy: &'static str) {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(policy),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

async fn handle(State(state): State<ServerState>, request: Request) -> Response {
    let (mut response, policy) = respond(state, request).await;
    add_security_headers(&mut response, policy);
    response
}

async fn respond(state: ServerState, request: Request) -> (Response, &'static str) {
    let method = request.method().clone();
    if method == Method::POST && state.upload {
        return (upload::receive(state.root, request).await, LISTING_POLICY);
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        return (StatusCode::METHOD_NOT_ALLOWED.into_response(), FILE_POLICY);
    }
    let raw_path = request.uri().path().to_owned();
    let features = state.features();
    let root = Arc::clone(&state.root);
    let lookup = tokio::task::spawn_blocking(move || lookup(&root, &raw_path, features)).await;
    let lookup = match lookup {
        Ok(lookup) => lookup,
        Err(error) => {
            eprintln!("Request failed: {error}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                FILE_POLICY,
            );
        }
    };
    match lookup {
        Lookup::NotFound => (StatusCode::NOT_FOUND.into_response(), FILE_POLICY),
        Lookup::Redirect(location) => (
            (
                StatusCode::MOVED_PERMANENTLY,
                [(header::LOCATION, location)],
            )
                .into_response(),
            FILE_POLICY,
        ),
        Lookup::Listing(html) => (Html(html).into_response(), LISTING_POLICY),
        Lookup::File(path) => match ServeFile::new(path).oneshot(request).await {
            Ok(response) => (response.map(Body::new), FILE_POLICY),
            Err(never) => match never {},
        },
    }
}

enum Lookup {
    NotFound,
    Redirect(String),
    Listing(String),
    File(PathBuf),
}

fn lookup(root: &Path, raw_path: &str, features: Features) -> Lookup {
    let Some(path) = resolve(root, raw_path) else {
        return Lookup::NotFound;
    };
    if !path.is_dir() {
        return Lookup::File(path);
    }
    // Relative links in the listing only work below a path that ends in a slash
    if !raw_path.ends_with('/') {
        return Lookup::Redirect(format!("{raw_path}/"));
    }
    match list(root, &path) {
        Ok(entries) => {
            let relative = path.strip_prefix(root).unwrap_or(Path::new(""));
            let title = format!("/{}", relative.to_string_lossy());
            Lookup::Listing(page::render(&title, path == root, &entries, features))
        }
        Err(error) => {
            eprintln!("{} cannot be read: {error}", path.display());
            Lookup::NotFound
        }
    }
}

/// Maps a URL path to a shared file; `None` for anything hidden or outside `root`.
pub fn resolve(root: &Path, raw_path: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for segment in raw_path.split('/').filter(|segment| !segment.is_empty()) {
        let bytes: Vec<u8> = percent_decode_str(segment).collect();
        // A leading dot also rules out "." and ".."
        if bytes.starts_with(b".") || bytes.contains(&b'/') || bytes.contains(&0) {
            return None;
        }
        path.push(segment_name(bytes)?);
    }
    let canonical = path.canonicalize().ok()?;
    is_shared(root, &canonical).then_some(canonical)
}

/// One decoded URL segment as a file name.
#[cfg(unix)]
fn segment_name(bytes: Vec<u8>) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes))
}

/// One decoded URL segment as a file name. Windows also splits paths at a backslash,
/// and `C:` or `\\server` would replace the whole path, so such names are refused.
#[cfg(windows)]
fn segment_name(bytes: Vec<u8>) -> Option<std::ffi::OsString> {
    let name = String::from_utf8(bytes).ok()?;
    if name.contains(['\\', ':']) {
        return None;
    }
    Some(name.into())
}

/// Symlinks may point anywhere, so the resolved target must still lie visibly inside `root`.
fn is_shared(root: &Path, canonical: &Path) -> bool {
    let Ok(relative) = canonical.strip_prefix(root) else {
        return false;
    };
    relative.components().all(|component| match component {
        Component::Normal(name) => !name.as_encoded_bytes().starts_with(b"."),
        _ => false,
    })
}

fn list(root: &Path, directory: &Path) -> std::io::Result<Vec<LocalEntry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let Ok(target) = entry.path().canonicalize() else {
            continue;
        };
        if !is_shared(root, &target) {
            continue;
        }
        let metadata = fs::metadata(&target)?;
        entries.push(LocalEntry {
            name,
            is_dir: metadata.is_dir(),
            size: metadata.len(),
        });
    }
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then(left.name.cmp(&right.name))
    });
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared_tree() -> (tempfile::TempDir, PathBuf) {
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("share");
        fs::create_dir_all(root.join("sub dir")).unwrap();
        fs::write(root.join("a.txt"), "a").unwrap();
        fs::write(root.join("sub dir").join("b.txt"), "b").unwrap();
        fs::write(root.join(".hidden"), "h").unwrap();
        fs::write(outer.path().join("secret.txt"), "s").unwrap();
        let root = root.canonicalize().unwrap();
        (outer, root)
    }

    /// Creating symlinks needs extra rights on Windows, so these cases run on Unix only.
    #[cfg(unix)]
    fn shared_tree_with_symlinks() -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::symlink;
        let (outer, root) = shared_tree();
        symlink(outer.path().join("secret.txt"), root.join("escape")).unwrap();
        symlink(root.join("a.txt"), root.join("inside")).unwrap();
        (outer, root)
    }

    #[cfg(unix)]
    #[test]
    fn follows_inner_symlinks_and_refuses_escaping_ones() {
        let (_outer, root) = shared_tree_with_symlinks();
        assert_eq!(resolve(&root, "/inside"), Some(root.join("a.txt")));
        assert_eq!(resolve(&root, "/escape"), None);
        let names: Vec<String> = list(&root, &root)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["sub dir", "a.txt", "inside"]);
    }

    #[test]
    fn resolves_shared_files_and_encoded_names() {
        let (_outer, root) = shared_tree();
        assert_eq!(resolve(&root, "/a.txt"), Some(root.join("a.txt")));
        assert_eq!(
            resolve(&root, "/sub%20dir/b.txt"),
            Some(root.join("sub dir/b.txt"))
        );
        assert_eq!(resolve(&root, "/"), Some(root.clone()));
    }

    #[test]
    fn rejects_traversal_hidden_and_escaping_symlinks() {
        let (_outer, root) = shared_tree();
        assert_eq!(resolve(&root, "/../secret.txt"), None);
        assert_eq!(resolve(&root, "/%2e%2e/secret.txt"), None);
        assert_eq!(resolve(&root, "/sub%20dir%2F..%2F..%2Fsecret.txt"), None);
        assert_eq!(resolve(&root, "/.hidden"), None);
        assert_eq!(resolve(&root, "/missing"), None);
    }

    #[test]
    fn listing_hides_hidden_entries() {
        let (_outer, root) = shared_tree();
        let names: Vec<String> = list(&root, &root)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["sub dir", "a.txt"]);
    }

    #[test]
    fn directories_without_slash_redirect() {
        let (_outer, root) = shared_tree();
        assert!(
            matches!(lookup(&root, "/sub%20dir", Features::default()), Lookup::Redirect(location) if location == "/sub%20dir/")
        );
        assert!(matches!(
            lookup(&root, "/sub%20dir/", Features::default()),
            Lookup::Listing(_)
        ));
        assert!(matches!(
            lookup(&root, "/a.txt", Features::default()),
            Lookup::File(_)
        ));
    }

    #[test]
    fn password_protects_listing_and_chat() {
        use crate::remote::{FetchError, RemoteClient};
        use reqwest::Url;

        let (_outer, root) = shared_tree();
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = ServerState {
            root: Arc::new(root),
            upload: true,
            chat: Some(Arc::new(ChatRoom::new(None))),
            password: Some(Arc::new(PasswordGuard::new("geheim123").unwrap())),
            keyshare: None,
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.spawn(serve(listener, state, std::future::pending()));

        let url = Url::parse(&format!("http://{address}/")).unwrap();
        let chat = url.join("/.chat/").unwrap();
        let mut client = RemoteClient::new(None).unwrap();
        assert!(matches!(client.list(&url), Err(FetchError::Unauthorized)));
        assert!(matches!(
            client.chat_poll(&chat, None, None),
            Err(FetchError::Unauthorized)
        ));
        client.set_password("falsch123".to_owned());
        assert!(matches!(client.list(&url), Err(FetchError::Unauthorized)));
        client.set_password("geheim123".to_owned());
        assert_eq!(client.list(&url).unwrap().entries.len(), 2);
        assert!(client.chat_poll(&chat, None, None).is_ok());
    }
}
