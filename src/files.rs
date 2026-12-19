use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

const MAX_NAME_ATTEMPTS: u32 = 1000;

/// The name comes from the remote side, so it must not leave the download directory.
pub fn safe_file_name(name: &str) -> anyhow::Result<&str> {
    let unsafe_character = |character: char| character == '/' || character.is_control();
    if name.is_empty() || name == "." || name == ".." || name.contains(unsafe_character) {
        bail!("Invalid file name: {name:?}");
    }
    Ok(name)
}

pub fn create_unique(directory: &Path, name: &str) -> anyhow::Result<(PathBuf, File)> {
    let original = Path::new(name);
    let stem = original
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let extension = original
        .extension()
        .and_then(|extension| extension.to_str());
    for attempt in 0..MAX_NAME_ATTEMPTS {
        let candidate = match (attempt, extension) {
            (0, _) => name.to_owned(),
            (_, Some(extension)) => format!("{stem} ({attempt}).{extension}"),
            (_, None) => format!("{stem} ({attempt})"),
        };
        let path = directory.join(candidate);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("{} cannot be created", path.display()));
            }
        }
    }
    bail!("No free file name for {name} in {}", directory.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rejects_names_that_leave_the_directory() {
        for name in ["", ".", "..", "../x", "a/b", "a\nb", "a\0b"] {
            assert!(safe_file_name(name).is_err(), "{name:?}");
        }
        assert!(safe_file_name("ok file.txt").is_ok());
    }

    #[test]
    fn never_overwrites_existing_files() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("a.txt"), "old").unwrap();
        let (first, _) = create_unique(directory.path(), "a.txt").unwrap();
        let (second, _) = create_unique(directory.path(), "a.txt").unwrap();
        assert_eq!(first, directory.path().join("a (1).txt"));
        assert_eq!(second, directory.path().join("a (2).txt"));
        assert_eq!(
            fs::read_to_string(directory.path().join("a.txt")).unwrap(),
            "old"
        );
    }
}
