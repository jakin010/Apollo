/// Words that name something a judge must not decide about a person. An aid, not
/// a guarantee: words with common other meanings, such as `black` or `patient`,
/// are left out.
pub(super) struct SensitiveWords {
    group: &'static str,
    words: &'static [&'static str],
}

impl SensitiveWords {
    const GROUPS: [Self; 5] = [
        Self {
            group: "age",
            words: &[
                "age", "aged", "minor", "child", "children", "kid", "teen", "teenager", "underage",
                "adolescent", "juvenile", "youth", "elderly",
            ],
        },
        Self {
            group: "ethnicity",
            words: &[
                "ethnic", "ethnicity", "race", "racial", "nationality", "asian", "hispanic",
                "latino", "latina", "arab", "african", "caucasian", "indigenous", "roma",
            ],
        },
        Self {
            group: "religion",
            words: &[
                "religion", "religious", "christian", "catholic", "protestant", "muslim", "islam",
                "islamic", "jew", "jewish", "hindu", "sikh", "buddhist", "atheist",
            ],
        },
        Self {
            group: "orientation",
            words: &[
                "gay", "lesbian", "bisexual", "homosexual", "heterosexual", "queer", "lgbt",
                "lgbtq", "orientation",
            ],
        },
        Self {
            group: "health",
            words: &[
                "health", "medical", "disease", "illness", "disability", "disabled", "depression",
                "hiv", "aids", "cancer", "diabetes", "pregnant", "pregnancy", "autism",
                "addiction", "diagnosis",
            ],
        },
    ];

    /// Each group that `text` names, with the first word that does, in lowercase.
    pub(super) fn named_in(text: &str) -> Vec<(&'static str, String)> {
        let text = text.to_lowercase();
        let words: Vec<&str> = text.split(|c: char| !c.is_alphabetic()).collect();
        Self::GROUPS
            .iter()
            .filter_map(|group| {
                let word = words.iter().find(|word| group.has(word))?;
                Some((group.group, (*word).to_string()))
            })
            .collect()
    }

    fn has(&self, word: &str) -> bool {
        self.words
            .iter()
            .any(|listed| *listed == word || Self::plural(listed) == word)
    }

    /// The plural of a listed noun. What it gives for another word is no English
    /// word, so it matches nothing.
    fn plural(word: &str) -> String {
        if let Some(stem) = word.strip_suffix("sis") {
            format!("{stem}ses")
        } else if let Some(stem) = word.strip_suffix('y').filter(|stem| !stem.ends_with('a')) {
            format!("{stem}ies")
        } else if word.ends_with('s') {
            format!("{word}es")
        } else {
            format!("{word}s")
        }
    }
}
