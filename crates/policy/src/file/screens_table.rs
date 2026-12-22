use apollo_domain::Stage;
use apollo_domain::model::ModelName;
use serde::Deserialize;

/// `[screens]`: what runs over the text, and the results a source must have.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreensTable {
    pub text: Option<TextScreensTable>,
    /// Without it, an image source is refused.
    pub image: Option<MediaScreensTable>,
    /// Without it, a video source is refused.
    pub video: Option<MediaScreensTable>,
}

impl ScreensTable {
    /// The key of the image screens.
    pub(crate) const IMAGE: &'static str = "screens.image";
    /// The key of the video screens.
    pub(crate) const VIDEO: &'static str = "screens.video";

    /// Every text screen, with its key.
    pub(crate) fn steps(&self) -> impl Iterator<Item = (String, &StepTable)> {
        let stages = self.text.iter().flat_map(TextScreensTable::stages);
        stages.flat_map(|(key, stage)| stage.steps(key))
    }

    /// The image screens, then the video screens, with their keys.
    pub(crate) fn media(&self) -> impl Iterator<Item = (&'static str, &MediaScreensTable)> {
        let kinds = [(Self::IMAGE, &self.image), (Self::VIDEO, &self.video)];
        kinds
            .into_iter()
            .filter_map(|(key, screens)| Some((key, screens.as_ref()?)))
    }

    /// Every required result of images, then of videos, with its key.
    pub(crate) fn required(&self) -> impl Iterator<Item = (String, &RequireTable)> {
        self.media()
            .flat_map(|(key, screens)| screens.required(key))
    }

    /// The first required result that one of `stages` gives, with its key.
    pub(crate) fn first_required_of(&self, stages: &[Stage]) -> Option<(String, &RequireTable)> {
        self.required().find(|(_, result)| {
            let mut steps = stages.iter().flat_map(|stage| &stage.steps);
            steps.any(|step| step.model == result.model)
        })
    }
}

/// `[screens.text]`: text classifiers, run over every field and text part.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextScreensTable {
    pub stages: Vec<StageTable>,
}

impl TextScreensTable {
    /// Every stage, with its key.
    pub(crate) fn stages(&self) -> impl Iterator<Item = (String, &StageTable)> {
        let stages = self.stages.iter().enumerate();
        stages.map(|(index, stage)| (format!("screens.text.stages[{index}]"), stage))
    }
}

/// `[[screens.text.stages]]`: steps that run at the same time.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageTable {
    pub steps: Vec<StepTable>,
}

impl StageTable {
    /// Every step, with its key; `key` is the stage's.
    pub(crate) fn steps(&self, key: String) -> impl Iterator<Item = (String, &StepTable)> {
        let steps = self.steps.iter().enumerate();
        steps.map(move |(index, step)| (format!("{key}.steps[{index}]"), step))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepTable {
    pub model: ModelName,
    pub stop_if: Option<StopIfTable>,
}

/// Skips a text's later stages when any of `labels` scores at or above
/// `threshold`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopIfTable {
    /// Label names of the step's model.
    pub labels: Vec<String>,
    pub threshold: f32,
}

/// `[screens.image]` and `[screens.video]`: the results a source of that kind
/// must have.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaScreensTable {
    pub require: Vec<RequireTable>,
}

impl MediaScreensTable {
    /// Every required result, with its key; `key` is this table's.
    pub(crate) fn required(
        &self, key: &'static str,
    ) -> impl Iterator<Item = (String, &RequireTable)> {
        let results = self.require.iter().enumerate();
        results.map(move |(index, result)| (format!("{key}.require[{index}]"), result))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequireTable {
    pub model: ModelName,
    /// The model whose text `model` read.
    pub from: Option<ModelName>,
}
