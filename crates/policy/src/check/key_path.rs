/// Every key an error or a warning can name, those of one table in the order a policy is
/// usually written in. An error's key that is missing here sorts wrong.
const KEY_ORDER: [&str; 39] = [
    "fields",
    "roles",
    "attributes",
    "screens",
    "text",
    "image",
    "video",
    "stages",
    "steps",
    "require",
    "injection",
    "tiers",
    "audit",
    "sets",
    "name",
    "id",
    "definition",
    "abstain",
    "labels",
    "model",
    "from",
    "label",
    "severity",
    "min_severity",
    "review_from",
    "provisional_threshold",
    "evidence",
    "floor",
    "trigger",
    "min_score",
    "min_count",
    "stop_if",
    "threshold",
    "base_rate",
    "rates",
    "below_review",
    "review",
    "triggered",
    "high",
];

/// The full path of a key, such as `sets[0].labels[1].severity`.
#[derive(Clone, Copy)]
pub(crate) struct KeyPath<'a>(pub(crate) &'a str);

impl KeyPath<'_> {
    /// The place of the key in a policy written in the usual order, whatever order
    /// the file uses: the rank of each name in the path, and the indexes between
    /// them. The names in `[attributes]` are the policy's own and have no rank.
    pub(crate) fn place(self) -> Vec<usize> {
        self.0
            .split(['.', '['])
            .map_while(|part| match part.strip_suffix(']') {
                Some(index) => index.parse().ok(),
                None => KEY_ORDER.iter().position(|key| *key == part),
            })
            .collect()
    }

    /// `key` under this path, quoted when TOML needs it quoted.
    pub(crate) fn join(self, key: &str) -> String {
        let bare = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
        let key = if bare {
            key.to_string()
        } else {
            format!("{key:?}")
        };
        if self.0.is_empty() {
            key
        } else {
            format!("{}.{key}", self.0)
        }
    }
}
