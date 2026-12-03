use std::path::PathBuf;

/// A throwaway directory, removed when dropped.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn create() -> anyhow::Result<Self> {
        let base = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("apollo");
        let scratch = Self(base.join(format!("calibrate-{}", uuid::Uuid::new_v4())));
        crate::daemon::create_private_dir(&scratch.0)?;
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
