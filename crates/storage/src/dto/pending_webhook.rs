/// A terminal item awaiting webhook delivery, returned by
/// [`items_pending_webhook`](crate::Storage::items_pending_webhook).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWebhook {
    pub task_id: String,
    pub item_index: usize,
}
