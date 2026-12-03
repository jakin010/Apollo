mod age;
mod stop;
mod tls;

use apollo_proto::Task;

/// An upload that sends a few bytes and then waits forever; its outcome.
fn held_upload(
    client: apollo_client::Client,
) -> tokio::task::JoinHandle<Result<Task, apollo_client::ClientError>> {
    use futures::StreamExt;
    tokio::spawn(async move {
        let init = apollo_client::StreamInit::models(apollo_proto::MediaKind::Image, ["nsfw"]);
        let chunks =
            futures::stream::once(async { vec![1, 2, 3] }).chain(futures::stream::pending());
        client.classify_stream(init, chunks).await
    })
}
