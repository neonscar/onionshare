use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{FromRequest, Multipart, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::io::AsyncWriteExt;

use crate::files::{create_unique, safe_file_name};
use crate::server::resolve;

/// Clients that send this get a plain answer instead of a redirect back to the listing.
const PLAIN_ACCEPT: &str = "text/plain";

/// Saves the files of a multipart upload into the directory of the request path.
pub async fn receive(root: Arc<PathBuf>, request: Request) -> Response {
    let raw_path = request.uri().path().to_owned();
    let wants_plain = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains(PLAIN_ACCEPT));
    let Some(directory) = resolve(&root, &raw_path).filter(|path| path.is_dir()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut multipart = match Multipart::from_request(request, &()).await {
        Ok(multipart) => multipart,
        Err(rejection) => return rejection.into_response(),
    };

    let mut saved = Vec::new();
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
        };
        // Browsers send an empty file field when nothing was chosen
        let Some(name) = field
            .file_name()
            .map(base_name)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        // Hidden files would be stored but never listed
        if name.starts_with('.') || safe_file_name(&name).is_err() {
            return (
                StatusCode::BAD_REQUEST,
                format!("Invalid file name: {name:?}"),
            )
                .into_response();
        }
        let target = directory.clone();
        let created = tokio::task::spawn_blocking(move || create_unique(&target, &name)).await;
        let (path, file) = match created {
            Ok(Ok(created)) => created,
            Ok(Err(error)) => return storage_failed(&format!("{error:#}")),
            Err(error) => return storage_failed(&error.to_string()),
        };
        let mut file = tokio::fs::File::from_std(file);
        let written = async {
            while let Some(chunk) = field.chunk().await.map_err(|error| error.to_string())? {
                file.write_all(&chunk)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            file.flush().await.map_err(|error| error.to_string())
        }
        .await;
        if let Err(error) = written {
            remove_partial(&path);
            return storage_failed(&error);
        }
        eprintln!("Received upload: {}", path.display());
        saved.push(file_name(&path));
    }

    if wants_plain {
        return (StatusCode::CREATED, saved.join("\n")).into_response();
    }
    (StatusCode::SEE_OTHER, [(header::LOCATION, raw_path)]).into_response()
}

/// Details stay in the local log: they contain paths that reveal the user name
/// and folders of this computer, which visitors must not learn.
fn storage_failed(details: &str) -> Response {
    eprintln!("Upload failed: {details}");
    (StatusCode::INTERNAL_SERVER_ERROR, "Upload failed").into_response()
}

/// Some browsers send the whole client path; only its last part is the name.
fn base_name(name: &str) -> String {
    name.rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn remove_partial(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        eprintln!(
            "Partial upload {} could not be removed: {error}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_name_drops_client_paths() {
        assert_eq!(base_name("C:\\Users\\a\\b.txt"), "b.txt");
        assert_eq!(base_name("/home/a/b.txt"), "b.txt");
        assert_eq!(base_name("b.txt"), "b.txt");
        assert_eq!(base_name("dir/"), "");
    }
}
