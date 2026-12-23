//! Test helpers: a failed read is a failed test.

use std::path::{Path, PathBuf};

/// A page of the repository's `docs/`.
#[derive(Debug, Clone)]
pub struct DocsPage {
    /// Its file name, such as `policy.md`.
    pub name: String,
    pub text: String,
}

/// A fenced block of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsBlock {
    /// The number of its first line in the page.
    pub line: usize,
    /// Without the indent of the fence.
    pub text: String,
}

impl DocsPage {
    pub fn read(name: &str) -> Self {
        let path = Self::folder().join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("docs/{name} should be readable: {e}"));
        Self {
            name: name.to_string(),
            text,
        }
    }

    /// Every page directly in `docs/`, by name.
    pub fn all() -> Vec<Self> {
        let entries = std::fs::read_dir(Self::folder()).expect("docs/ should be readable");
        let mut names: Vec<String> = entries
            .map(|entry| entry.expect("docs/ should be readable").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| Path::new(name).extension().is_some_and(|e| e == "md"))
            .collect();
        names.sort();
        assert!(!names.is_empty(), "docs/ has no pages");
        names.iter().map(|name| Self::read(name)).collect()
    }

    fn folder() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs")
    }

    /// Its blocks in `language`, such as `toml`.
    pub fn blocks(&self, language: &str) -> Vec<DocsBlock> {
        let mut blocks = Vec::new();
        // The open block, its indent, and whether it is in `language`.
        let mut open: Option<(DocsBlock, usize, bool)> = None;
        for (number, line) in (1..).zip(self.text.lines()) {
            let content = line.trim_start();
            let Some((block, indent, wanted)) = &mut open else {
                if let Some(found) = content.strip_prefix("```") {
                    let block = DocsBlock {
                        line: number + 1,
                        text: String::new(),
                    };
                    let indent = line.len() - content.len();
                    open = Some((block, indent, found.trim() == language));
                }
                continue;
            };
            if content.trim_end() == "```" {
                if *wanted {
                    blocks.push(block.clone());
                }
                open = None;
            } else {
                let cut = (line.len() - content.len()).min(*indent);
                block.text.push_str(&line[cut..]);
                block.text.push('\n');
            }
        }
        assert!(open.is_none(), "docs/{} ends in a block", self.name);
        blocks
    }

    /// The rows of its tables that start with a name in backticks: that name,
    /// and the cells after it.
    pub fn rows(&self) -> Vec<(String, Vec<String>)> {
        let rows = self.text.lines().filter_map(|line| {
            let (name, rest) = line.strip_prefix("| `")?.split_once("` |")?;
            let cells = rest.split('|').map(|cell| cell.trim().to_string());
            Some((name.to_string(), cells.collect()))
        });
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_gives_the_blocks_of_one_language_without_their_indent() {
        let page = DocsPage {
            name: "made-up.md".into(),
            text:
                "# T\n\n```toml\na = 1\n  b = 2\n```\n- x\n\n  ```toml\n  c = 3\n\n    d\n  ```\n\
                   ```\n```toml\n```\n"
                    .into(),
        };
        let block = |line, text: &str| DocsBlock {
            line,
            text: text.into(),
        };
        assert_eq!(
            page.blocks("toml"),
            [block(4, "a = 1\n  b = 2\n"), block(10, "c = 3\n\n  d\n")]
        );
        assert_eq!(page.blocks("bash"), []);
    }

    #[test]
    fn a_page_gives_the_rows_that_start_with_a_name() {
        let page = DocsPage {
            name: "made-up.md".into(),
            text: "| Key | Default |\n|---|---|\n| `a.b` | `1` | text |\n| plain | x |\n".into(),
        };
        assert_eq!(
            page.rows(),
            [(
                "a.b".to_string(),
                vec!["`1`".to_string(), "text".to_string(), String::new()]
            )]
        );
    }
}
