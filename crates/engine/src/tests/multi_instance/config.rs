use std::path::Path;
use std::time::Duration;

/// A one-second lease: renewed every third of a second, taken over a second
/// after it lapses, and an instance is settled (may take lapsed ones over) a
/// second after it starts.
pub(super) const SHORT_LEASE: &str = "[database]\nlease_secs = 1\n";

/// [`SHORT_LEASE`], in time.
pub(super) const LEASE: Duration = Duration::from_secs(1);

/// A `[models.hash]` PDQ block list in `dir`, its one entry `hash` (two hex
/// digits, repeated) in category `id` named `name`. Any image matches it
/// (`max_distance = 256`), so a result shows which list answered. No weights.
pub(super) fn pdq_model(dir: &Path, hash: &str, id: u32, name: &str) -> String {
    let list = dir.join(format!("{name}.txt"));
    std::fs::write(&list, format!("{} {id}\n", hash.repeat(32))).unwrap();
    format!(
        "[models.hash]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ {id} = \"{name}\" }}\nmax_distance = 256\nmin_quality = 0\n",
        list.display()
    )
}
