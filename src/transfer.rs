use std::path::PathBuf;
use std::thread;

use reqwest::Url;

use crate::listing::Entry;
use crate::page::format_size;
use crate::remote::RemoteClient;

const PERCENT: u64 = 100;

pub enum TransferEvent {
    Progress {
        name: String,
        done: u64,
        total: Option<u64>,
    },
    Finished {
        name: String,
        result: Result<PathBuf, String>,
    },
    Uploaded {
        name: String,
        result: Result<(), String>,
    },
}

impl TransferEvent {
    /// One status line for the user.
    pub fn describe(&self) -> String {
        match self {
            TransferEvent::Progress {
                name,
                done,
                total: Some(total),
            } if *total > 0 => format!(
                "{name}: {} % ({} of {})",
                done * PERCENT / total,
                format_size(*done),
                format_size(*total)
            ),
            TransferEvent::Progress { name, done, .. } => {
                format!("{name}: {}", format_size(*done))
            }
            TransferEvent::Finished {
                name,
                result: Ok(path),
            } => format!("{name} saved: {}", path.display()),
            TransferEvent::Finished {
                name,
                result: Err(error),
            } => format!("{name} failed: {error}"),
            TransferEvent::Uploaded {
                name,
                result: Ok(()),
            } => format!("{name} uploaded"),
            TransferEvent::Uploaded {
                name,
                result: Err(error),
            } => format!("Upload of {name} failed: {error}"),
        }
    }
}

/// Downloads `entry` into `directory` in the background and reports each step.
pub fn spawn_download(
    client: RemoteClient,
    entry: Entry,
    directory: PathBuf,
    report: impl Fn(TransferEvent) + Send + 'static,
) {
    thread::spawn(move || {
        let progress = |done, total| {
            report(TransferEvent::Progress {
                name: entry.name.clone(),
                done,
                total,
            })
        };
        let result = client
            .download(&entry.url, &directory, &entry.name, progress)
            .map_err(|error| error.to_string());
        report(TransferEvent::Finished {
            name: entry.name,
            result,
        });
    });
}

/// Uploads the local file `path` into the remote directory `directory_url` in the background.
pub fn spawn_upload(
    client: RemoteClient,
    path: PathBuf,
    directory_url: Url,
    report: impl Fn(TransferEvent) + Send + 'static,
) {
    thread::spawn(move || {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let result = client
            .upload(&directory_url, &path)
            .map(|_| ())
            .map_err(|error| error.to_string());
        report(TransferEvent::Uploaded { name, result });
    });
}
