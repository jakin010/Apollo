use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::{AttributeValue, PartContent, SubjectField, SubjectPart};
use crate::value::text_hash;

/// What a Judge request describes, such as a profile with its posts.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Subject {
    /// In the request's order, which settles ties and the review order.
    pub fields: Vec<SubjectField>,
    /// In the request's order, like the fields.
    pub parts: Vec<SubjectPart>,
    pub attributes: BTreeMap<String, AttributeValue>,
}

impl Subject {
    /// The hashes results made from the subject's own texts are cached under:
    /// each field's and each text part's.
    pub fn content_hashes(&self) -> BTreeSet<String> {
        let fields = self.fields.iter().map(|field| field.text.as_str());
        let parts = self.parts.iter().filter_map(|part| match &part.content {
            PartContent::Text(text) => Some(text.as_str()),
            PartContent::Source(_) => None,
        });
        fields.chain(parts).map(text_hash).collect()
    }
}

// Attribute names are the caller's until a policy has checked them, so only
// their number is shown.
impl fmt::Debug for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            fields,
            parts,
            attributes,
        } = self;
        f.debug_struct("Subject")
            .field("fields", fields)
            .field("parts", parts)
            .field("attributes", &attributes.len())
            .finish()
    }
}
