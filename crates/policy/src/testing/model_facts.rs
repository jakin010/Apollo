use apollo_domain::model::{ModelInput, ModelLabels};
use apollo_domain::{Architecture, Confirm, Label};

use crate::{KeptScores, ModelFacts, ModelFactsMap, ModelTrigger};

/// An enabled, pinned model with these labels (ids from 0) and no other
/// setting. Its cut by count is the one its architecture always has.
pub fn plain_facts(architecture: Architecture, labels: &[&str]) -> ModelFacts {
    let names: Vec<String> = labels.iter().map(ToString::to_string).collect();
    let top_five = architecture == Architecture::Vit || architecture.input() == ModelInput::Text;
    ModelFacts {
        architecture,
        enabled: true,
        labels: ModelLabels::Known(Label::indexed(&names)),
        trigger: None,
        kept: KeptScores::default(),
        max_kept: top_five.then_some(5),
        emits_hashes: false,
        video_strategy: false,
        confirm: None,
        scan: None,
        early_exit: false,
        scan_from_trigger: false,
        pinned: true,
        added_at_restart: false,
    }
}

/// The models of the example policy: `toxicity`, `spam`, `injection`, `nsfw`,
/// `scene`, `known` and `ocr`, all with known labels. The image models take
/// videos too. `nsfw` stops its video scans on its trigger; `scene` is the only
/// other one with a trigger.
pub fn example_facts() -> ModelFactsMap {
    let toxicity = plain_facts(
        Architecture::Modernbert,
        &[
            "TOXICITY", "SEVERE_TOXICITY", "IDENTITY_ATTACK", "INSULT", "PROFANITY", "THREAT",
            "SEXUALLY_EXPLICIT",
        ],
    );
    let spam = plain_facts(Architecture::Distilbert, &["ham", "spam"]);
    let injection = plain_facts(Architecture::DebertaV2, &["SAFE", "INJECTION"]);

    let nsfw_trigger = ModelTrigger {
        labels: vec![1],
        threshold: 0.85,
    };
    let nsfw = ModelFacts {
        trigger: Some(nsfw_trigger.clone()),
        video_strategy: true,
        confirm: Some(Confirm {
            frames: 1,
            window: 1.0,
        }),
        scan: Some(nsfw_trigger),
        early_exit: true,
        scan_from_trigger: true,
        ..plain_facts(Architecture::Vit, &["normal", "nsfw"])
    };

    let scene_trigger = ModelTrigger {
        labels: vec![1],
        threshold: 0.6,
    };
    let scene = ModelFacts {
        trigger: Some(scene_trigger.clone()),
        kept: KeptScores {
            default: 0.2,
            ..KeptScores::default()
        },
        video_strategy: true,
        scan: Some(scene_trigger),
        scan_from_trigger: true,
        ..plain_facts(Architecture::Siglip, &["beach", "weapon", "street"])
    };

    // A pdq model's label ids are its configured categories, here `1`.
    let known = ModelFacts {
        labels: ModelLabels::Known(vec![Label {
            id: 1,
            name: "abuse".to_string(),
        }]),
        emits_hashes: true,
        video_strategy: true,
        ..plain_facts(Architecture::Pdq, &[])
    };
    let ocr = ModelFacts {
        video_strategy: true,
        ..plain_facts(Architecture::PaddleocrVl, &[])
    };

    let mut facts = ModelFactsMap::default();
    for (name, model) in [
        ("toxicity", toxicity),
        ("spam", spam),
        ("injection", injection),
        ("nsfw", nsfw),
        ("scene", scene),
        ("known", known),
        ("ocr", ocr),
    ] {
        facts.insert(name.parse().unwrap(), model);
    }
    facts
}

/// [`example_facts`] with the model `name` changed.
pub fn facts_with(name: &str, change: impl FnOnce(&mut ModelFacts)) -> ModelFactsMap {
    let mut facts = example_facts();
    let name = name.parse().unwrap();
    let mut changed = facts.get(&name).unwrap().clone();
    change(&mut changed);
    facts.insert(name, changed);
    facts
}

/// Makes the labels of a model unknown; a change for [`facts_with`].
pub fn pending(facts: &mut ModelFacts) {
    facts.labels = ModelLabels::LabelsPending;
}
