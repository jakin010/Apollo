use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};

use super::{Example, Kind};

/// Subdirectory names that mean "none of the labels".
const NEGATIVE_DIRS: &[&str] = &["negative", "negatives", "none", "clean"];

/// The examples to calibrate on.
pub(super) struct Dataset {
    pub(super) examples: Vec<Example>,
    /// How many files were skipped (not an image, video or text).
    pub(super) skipped: usize,
}

impl Dataset {
    /// Read the examples from a directory or a manifest.
    pub(super) fn load(data: &Path) -> anyhow::Result<Self> {
        if data.is_dir() {
            Self::from_directory(data)
        } else {
            Self::from_manifest(data)
        }
    }

    fn from_directory(root: &Path) -> anyhow::Result<Self> {
        let mut examples = Vec::new();
        let mut skipped = 0;
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
            .with_context(|| format!("reading {}", root.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        dirs.sort();
        for dir in dirs {
            if !dir.is_dir() {
                skipped += 1;
                continue;
            }
            let name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("{} is not a UTF-8 name", dir.display()))?
                .to_string();
            let labels = if NEGATIVE_DIRS.contains(&name.to_ascii_lowercase().as_str()) {
                Vec::new()
            } else {
                vec![name]
            };
            let mut files = Vec::new();
            collect_files(&dir, &mut files)?;
            files.sort();
            for path in files {
                match Kind::of(&path) {
                    Some(kind) => examples.push(Example {
                        path,
                        kind,
                        labels: labels.clone(),
                    }),
                    None => skipped += 1,
                }
            }
        }
        Ok(Self { examples, skipped })
    }

    fn from_manifest(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let base = path.parent().unwrap_or(Path::new("."));
        let mut examples = Vec::new();
        let mut skipped = 0;
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let entry: ManifestLine = serde_json::from_str(line)
                .with_context(|| format!("{}:{}: not a manifest line", path.display(), n + 1))?;
            let file = if entry.path.is_relative() {
                base.join(&entry.path)
            } else {
                entry.path
            };
            let labels = entry
                .labels
                .iter()
                .map(|v| match v {
                    serde_json::Value::String(s) => Ok(s.clone()),
                    serde_json::Value::Number(n) => Ok(n.to_string()),
                    other => Err(anyhow!(
                        "{}:{}: a label must be a name or an id, not {other}",
                        path.display(),
                        n + 1
                    )),
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            match Kind::of(&file) {
                Some(kind) => examples.push(Example {
                    path: file,
                    kind,
                    labels,
                }),
                None => skipped += 1,
            }
        }
        Ok(Self { examples, skipped })
    }

    /// The directories the examples are in.
    pub(super) fn roots(&self) -> BTreeSet<String> {
        self.examples
            .iter()
            .filter_map(|e| e.path.canonicalize().ok()?.parent().map(Path::to_path_buf))
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }
}

#[derive(serde::Deserialize)]
struct ManifestLine {
    path: PathBuf,
    #[serde(default)]
    labels: Vec<serde_json::Value>,
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}
