use apollo_domain::subject::JudgeName;
use apollo_engine::DeletedSubject;
use apollo_engine::submit::SubjectKey;
use apollo_proto as pb;

use super::judge_request::judge_name;

/// A `DeleteSubjectRequest` whose shape was checked. An error repeats nothing
/// of the request.
#[derive(Debug)]
pub(crate) struct DeleteSubjectRequest {
    pub(crate) subject_key: SubjectKey,
    /// `None` for every judge.
    pub(crate) judge: Option<JudgeName>,
    pub(crate) keep_sources: bool,
}

impl TryFrom<pb::DeleteSubjectRequest> for DeleteSubjectRequest {
    type Error = String;

    fn try_from(req: pb::DeleteSubjectRequest) -> Result<Self, String> {
        Ok(Self {
            subject_key: SubjectKey::try_from(req.subject_key).map_err(|e| e.to_string())?,
            judge: (!req.judge.is_empty())
                .then(|| judge_name(&req.judge))
                .transpose()?,
            keep_sources: req.keep_sources,
        })
    }
}

pub(crate) fn deleted_subject_to_proto(deleted: DeletedSubject) -> pb::DeleteSubjectReply {
    let DeletedSubject {
        task_ids,
        source_ids,
        more,
        earlier_secret_tasks,
    } = deleted;
    pb::DeleteSubjectReply {
        task_ids,
        source_ids,
        more,
        earlier_secret_tasks,
    }
}
