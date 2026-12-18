use apollo_domain as dom;
use apollo_engine::Catalog;
use apollo_proto as pb;

/// `ListModels`.
pub(crate) fn catalog_to_proto(catalog: Catalog) -> pb::legacy::ListModelsResponse {
    let trigger = |t: apollo_engine::Trigger| pb::legacy::Trigger {
        labels: t.labels,
        threshold: t.threshold,
    };
    let models = catalog
        .models
        .into_iter()
        .map(|m| pb::legacy::ModelInfo {
            name: m.name,
            architecture: m.architecture.as_str().to_string(),
            repo: m.repo,
            accepts: m
                .accepts
                .into_iter()
                .map(|k| media_kind_to_proto(k) as i32)
                .collect(),
            enabled: m.enabled,
            loaded: m.loaded,
            labels: m
                .labels
                .into_iter()
                .map(|l| pb::legacy::Label {
                    id: l.id,
                    name: l.name,
                })
                .collect(),
            trigger: m.trigger.map(trigger),
            video_strategy: m.video_strategy.unwrap_or_default(),
            output: match m.output {
                dom::OutputKind::Classification => pb::legacy::ModelOutputKind::Classification,
                dom::OutputKind::Text => pb::legacy::ModelOutputKind::Text,
            } as i32,
            config_revision: m.config_revision.unwrap_or_default(),
        })
        .collect();
    let pipelines = catalog
        .pipelines
        .into_iter()
        .map(|p| pb::legacy::PipelineInfo {
            name: p.name,
            steps: p
                .steps
                .into_iter()
                .map(|s| pb::legacy::PipelineStepInfo {
                    models: s.models,
                    stop_if: s.stop_if.map(|g| pb::legacy::StopIf {
                        model: g.model,
                        trigger: Some(trigger(g.trigger)),
                    }),
                    input: s.input.unwrap_or_default(),
                })
                .collect(),
            revision: p.revision,
        })
        .collect();
    pb::legacy::ListModelsResponse { models, pipelines }
}

fn media_kind_to_proto(k: dom::MediaKind) -> pb::MediaKind {
    match k {
        dom::MediaKind::Image => pb::MediaKind::Image,
        dom::MediaKind::Video => pb::MediaKind::Video,
        dom::MediaKind::Audio => pb::MediaKind::Audio,
        dom::MediaKind::Text => pb::MediaKind::Text,
    }
}
