use std::path::Path;

use apollo_media::{LocalMedia, MediaError};

use crate::uploads::Uploads;

/// Where a run gets the uploads its task names.
pub(super) enum UploadSource {
    /// The folder the server stages uploads in.
    Folder(Uploads),
}

impl UploadSource {
    /// The upload at `path`. Refused when it isn't staged there (see
    /// [`Uploads::is_staged`]), is no regular file, such as a link to a file
    /// elsewhere, or has a `%` in its name: ffmpeg reads `%d.png` as a pattern
    /// and opens `1.png`, which nothing checked. One that is gone fails when it
    /// is read.
    pub(super) fn open(&self, path: &Path) -> Result<LocalMedia, MediaError> {
        match self {
            Self::Folder(uploads)
                if uploads.is_staged(path)
                    && !path
                        .file_name()
                        .is_some_and(|name| name.as_encoded_bytes().contains(&b'%'))
                    && !path.symlink_metadata().is_ok_and(|found| !found.is_file()) =>
            {
                Ok(LocalMedia::adopt(path.to_path_buf()))
            }
            Self::Folder(_) => Err(MediaError::Refused(format!(
                "{} is not an upload this server staged",
                path.display()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_staged_upload_is_opened_where_it_lies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mine.ppm");
        std::fs::write(&path, b"mine").unwrap();
        let source = UploadSource::Folder(Uploads::new(dir.path().to_path_buf()));

        let media = source.open(&path).unwrap();

        assert_eq!(media.path(), path);
        assert_eq!(media.read_bytes().unwrap(), b"mine");
    }

    #[cfg(unix)]
    #[test]
    fn what_is_no_regular_file_is_refused_in_the_folder_too() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("uploads");
        std::fs::create_dir(&folder).unwrap();
        let private = dir.path().join("private.ppm");
        std::fs::write(&private, b"private").unwrap();
        let link = folder.join("link.ppm");
        std::os::unix::fs::symlink(&private, &link).unwrap();

        let nested = folder.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let source = UploadSource::Folder(Uploads::new(folder.clone()));

        for path in [link, nested] {
            let opened = source.open(&path);
            assert!(matches!(opened, Err(MediaError::Refused(_))), "{path:?}");
        }
        let gone = source.open(&folder.join("gone.ppm")).unwrap();
        assert!(matches!(gone.read_bytes(), Err(MediaError::Io { .. })));
    }

    #[test]
    fn a_name_ffmpeg_reads_as_a_pattern_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        // Only the name counts: the folder is the server's own choice.
        let folder = dir.path().join("100%d");
        std::fs::create_dir(&folder).unwrap();
        let source = UploadSource::Folder(Uploads::new(folder.clone()));
        std::fs::write(folder.join("1.png"), b"another file").unwrap();
        std::fs::write(folder.join("%02d.png"), b"there itself").unwrap();

        for name in ["%d.png", "%02d.png", "a%*.png"] {
            let opened = source.open(&folder.join(name));
            assert!(matches!(opened, Err(MediaError::Refused(_))), "{name}");
        }
        assert!(source.open(&folder.join("1.png")).is_ok());
    }

    #[test]
    fn an_upload_outside_the_folder_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let make = |folder: &str| -> PathBuf {
            let folder = dir.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("file.ppm"), b"private").unwrap();
            folder
        };
        let folder = make("main/uploads");
        let (nested, other_main) = (make("main/uploads/nested"), make("other/uploads"));
        make("main");
        let mut outside = vec![
            folder.join("../file.ppm"),
            folder.join("nested/../file.ppm"),
            folder.join(".."),
            folder.clone(),
            nested.join("file.ppm"),
            other_main.join("file.ppm"),
            PathBuf::from("file.ppm"),
            PathBuf::new(),
        ];
        #[cfg(unix)]
        {
            let link = folder.join("link");
            std::os::unix::fs::symlink(&other_main, &link).unwrap();
            assert!(link.join("file.ppm").exists());
            outside.push(link.join("file.ppm"));
        }
        let source = UploadSource::Folder(Uploads::new(folder));

        for path in outside {
            let refused = source.open(&path).err();

            let Some(MediaError::Refused(message)) = refused else {
                panic!("{path:?} is not refused: {refused:?}");
            };
            assert_eq!(
                message,
                format!("{} is not an upload this server staged", path.display())
            );
        }
    }
}
