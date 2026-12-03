use std::path::{Path, PathBuf};

use anyhow::Context;

pub(crate) trait DirFilesExt {
    /// Every file in this directory and the ones below it, sorted. A linked
    /// file is included, a linked directory is not entered (it may lead back
    /// up).
    fn files_below(&self) -> anyhow::Result<Vec<PathBuf>>;

    /// What is in this directory, sorted. Fails on an entry that can't be read.
    fn sorted_entries(&self) -> anyhow::Result<Vec<PathBuf>>;
}

impl DirFilesExt for Path {
    fn files_below(&self) -> anyhow::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for path in self.sorted_entries()? {
            let kind = std::fs::symlink_metadata(&path)
                .with_context(|| format!("reading {}", path.display()))?
                .file_type();
            if kind.is_dir() {
                files.extend(path.files_below()?);
            } else if !(kind.is_symlink() && path.is_dir()) {
                files.push(path);
            }
        }
        Ok(files)
    }

    fn sorted_entries(&self) -> anyhow::Result<Vec<PathBuf>> {
        let reading = || format!("reading {}", self.display());
        let mut entries = std::fs::read_dir(self)
            .with_context(reading)?
            .map(|entry| entry.map(|e| e.path()).with_context(reading))
            .collect::<anyhow::Result<Vec<_>>>()?;
        entries.sort();
        Ok(entries)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_linked_file_is_found_and_a_linked_directory_is_not_entered() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("b")).unwrap();
        std::fs::write(root.join("b/two.jpg"), "").unwrap();
        std::fs::write(root.join("a.jpg"), "").unwrap();
        std::os::unix::fs::symlink(root, root.join("b/loop")).unwrap();
        std::os::unix::fs::symlink(root.join("a.jpg"), root.join("c.jpg")).unwrap();
        assert_eq!(
            root.files_below().unwrap(),
            ["a.jpg", "b/two.jpg", "c.jpg"].map(|f| root.join(f))
        );
    }

    #[test]
    fn a_directory_that_cannot_be_read_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = dir.path().join("missing").files_below().unwrap_err();
        assert!(format!("{err:#}").contains("missing"), "{err:#}");
    }
}
