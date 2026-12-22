use std::collections::BTreeMap;

use apollo_domain::model::ModelName;
use apollo_domain::{Architecture, Classification, Label, Prediction};

use super::*;
use crate::testing::{example_facts, facts_with, pending, plain_facts};

const SIX: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

/// Just above 0.90.
fn above_090() -> f32 {
    0.90_f32.next_up()
}

fn name(name: &str) -> ModelName {
    name.parse().unwrap()
}

#[test]
fn a_trigger_gives_its_threshold_only_for_the_labels_it_covers() {
    let facts = ModelFacts {
        trigger: Some(ModelTrigger {
            labels: vec![0, 2],
            threshold: 0.85,
        }),
        ..plain_facts(Architecture::Vit, &["a", "b", "c"])
    };
    assert_eq!(facts.trigger_for(0), Some(0.85));
    assert_eq!(facts.trigger_for(1), None);
    assert_eq!(facts.trigger_for(2), Some(0.85));
}

#[test]
fn a_model_without_a_trigger_has_none_for_any_label() {
    // What its scan acts on is not a trigger.
    let facts = ModelFacts {
        scan: Some(ModelTrigger {
            labels: vec![0],
            threshold: 0.85,
        }),
        ..plain_facts(Architecture::Vit, &["a"])
    };
    assert_eq!(facts.trigger_for(0), None);
}

#[test]
fn the_lowest_kept_score_is_0_without_a_floor() {
    assert_eq!(plain_facts(Architecture::Bert, &["a"]).lowest_kept(0), 0.0);
}

#[test]
fn a_labels_own_floor_wins_over_the_default_above_and_below_it() {
    let facts = ModelFacts {
        kept: KeptScores {
            default: 0.5,
            by_label: BTreeMap::from([(1, 0.7), (2, 0.3), (3, 0.0)]),
        },
        ..plain_facts(Architecture::Siglip, &["a", "b", "c", "d"])
    };
    assert_eq!(facts.lowest_kept(0), 0.5);
    assert_eq!(facts.lowest_kept(1), 0.7);
    assert_eq!(facts.lowest_kept(2), 0.3);
    assert_eq!(facts.lowest_kept(3), 0.0);
}

#[test]
fn the_top_5_can_hide_a_label_only_from_six_labels_on() {
    for architecture in [Architecture::Vit, Architecture::Bert] {
        assert!(!plain_facts(architecture, &SIX[..5]).can_hide(0.5));
        assert!(plain_facts(architecture, &SIX).can_hide(0.5));
    }
}

#[test]
fn the_top_5_never_hides_a_label_above_090() {
    for architecture in [Architecture::Vit, Architecture::Bert] {
        let facts = plain_facts(architecture, &SIX);
        assert!(facts.can_hide(0.90));
        assert!(!facts.can_hide(above_090()));
    }
}

#[test]
fn can_hide_agrees_with_what_a_result_leaves_out() {
    for labels in [&SIX[..5], &SIX[..]] {
        let facts = plain_facts(Architecture::Bert, labels);
        for score in [0.0, 0.5, 0.90, above_090(), 1.0] {
            // Every other label scores the highest there is; on a tie the
            // first ones stay.
            let mut predictions: Vec<_> = (1..labels.len() as u32)
                .map(|id| Prediction::new(id, "", 1.0))
                .collect();
            predictions.push(Prediction::new(0, "", score));
            let kept = Classification::from_top(predictions).predictions;
            let hidden = kept.iter().all(|prediction| prediction.label != 0);
            assert_eq!(
                facts.can_hide(score),
                hidden,
                "{} labels at {score}",
                labels.len()
            );
        }
    }
}

#[test]
fn siglips_max_results_can_hide_a_label_at_any_score() {
    let facts = ModelFacts {
        max_kept: Some(1),
        ..plain_facts(Architecture::Siglip, &["a", "b"])
    };
    assert!(facts.can_hide(0.95));
    assert!(facts.can_hide(0.5));

    let as_many_as_labels = ModelFacts {
        max_kept: Some(2),
        ..facts
    };
    assert!(!as_many_as_labels.can_hide(0.5));
}

#[test]
fn a_model_without_a_cut_by_count_hides_nothing() {
    assert!(!plain_facts(Architecture::Siglip, &SIX).can_hide(0.5));
}

#[test]
fn a_model_with_pending_labels_is_not_said_to_hide_any() {
    let mut bert = plain_facts(Architecture::Bert, &SIX);
    pending(&mut bert);
    assert!(!bert.can_hide(0.5));
    let mut siglip = ModelFacts {
        max_kept: Some(1),
        ..plain_facts(Architecture::Siglip, &SIX)
    };
    pending(&mut siglip);
    assert!(!siglip.can_hide(0.5));
}

#[test]
fn labels_named_gives_every_label_with_exactly_that_name() {
    let mut facts = plain_facts(Architecture::Bert, &["spam", "ham", "Spam", "ham"]);
    let ids = |name: &str| -> Vec<u32> {
        facts
            .labels_named(name)
            .iter()
            .map(|label| label.id)
            .collect()
    };
    assert_eq!(ids("eggs"), [0_u32; 0]);
    assert_eq!(ids("spam"), [0]);
    assert_eq!(ids("Spam"), [2]);
    assert_eq!(ids("SPAM"), [0_u32; 0]);
    assert_eq!(ids("spa"), [0_u32; 0]);
    assert_eq!(ids("ham"), [1, 3]);
    pending(&mut facts);
    assert!(facts.labels_named("spam").is_empty());
}

#[test]
fn set_labels_makes_pending_labels_known_and_changes_nothing_else() {
    let known = example_facts();
    let nsfw = name("nsfw");
    let mut facts = facts_with("nsfw", pending);
    assert!(facts.get(&nsfw).unwrap().labels.is_pending());

    let labels = Label::indexed(&["normal".to_string(), "nsfw".to_string()]);
    assert!(facts.set_labels(&nsfw, labels));
    assert_eq!(facts, known);
}

#[test]
fn set_labels_refuses_a_model_that_is_not_there() {
    let mut facts = example_facts();
    assert!(!facts.set_labels(&name("other"), Vec::new()));
    assert_eq!(facts, example_facts());
}

#[test]
fn inserting_a_model_again_replaces_its_facts() {
    let mut facts = ModelFactsMap::default();
    assert_eq!(facts.get(&name("m")), None);
    facts.insert(name("m"), plain_facts(Architecture::Vit, &["a"]));
    let bert = plain_facts(Architecture::Bert, &["b"]);
    facts.insert(name("m"), bert.clone());
    assert_eq!(facts.iter().collect::<Vec<_>>(), [(&name("m"), &bert)]);
}

#[test]
fn the_example_has_its_seven_models_by_name() {
    let facts = example_facts();
    let names: Vec<&str> = facts.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "injection", "known", "nsfw", "ocr", "scene", "spam", "toxicity"
        ]
    );
}
