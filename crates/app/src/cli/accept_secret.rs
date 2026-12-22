//! `accept-secret`: tell the database that the subject secret was changed on
//! purpose.

use std::fmt;
use std::path::PathBuf;

use anyhow::{Context, Result};
use apollo_config::{Backend, Config, ConfigError};
use apollo_domain::privacy::SecretId;
use apollo_storage::OwnerScope;
use apollo_storage::store::Storage;
use clap::Args;

use crate::ext::{ConfigExt, DatabaseConfigExt};

#[derive(Args)]
pub(super) struct AcceptSecretArgs {
    /// Config file whose `[privacy]` and `[database]` to use (default: the
    /// standard path).
    #[arg(long)]
    pub(super) config: Option<PathBuf>,
}

impl AcceptSecretArgs {
    /// Make the database accept the secret in the config's secret file.
    pub(super) fn run(self) -> Result<()> {
        let path = self.config.unwrap_or_else(Config::default_path);
        let config =
            Config::load(Some(&path)).with_context(|| format!("loading {}", path.display()))?;
        let file = config.privacy.subject_secret()?.ok_or_else(|| {
            ConfigError::Validation(vec![
                "privacy.subject_key_secret_file is not set: set it to the file with the secret"
                    .into(),
            ])
        })?;
        if file.readable_by_others {
            eprintln!(
                "warning: others can read the file of privacy.subject_key_secret_file; let only \
                 the server's user read it (chmod 600)"
            );
        }
        let database = &config.database;
        if database.backend == Backend::Sqlite {
            // Opening the database would make a missing file.
            let path = database.sqlite.clone().unwrap_or_default().path;
            std::fs::metadata(&path)
                .with_context(|| format!("database.sqlite.path `{path}` can't be opened"))?;
        }
        let node = config.node_id().context("reading the node id")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("starting a runtime")?;
        let accepted = runtime.block_on(async {
            let db = apollo_storage::store::open(database)
                .await
                .context("opening the database")?;
            database
                .within_timeout(SecretAccepted::accept(db.as_ref(), file.secret.id(), &node))
                .await
                .context("accepting the secret may be half done; it is safe to run this again")
        })?;
        print!("{accepted}");
        Ok(())
    }
}

/// What [`SecretAccepted::accept`] did.
#[derive(Debug, PartialEq, Eq)]
struct SecretAccepted {
    id: SecretId,
    /// The id stored before, which is `id` when nothing changed.
    before: Option<SecretId>,
    /// The judge tasks of every owner whose hashes another secret made.
    under_others: u64,
}

impl SecretAccepted {
    /// Store `id` (from `node`) as the one the database accepts, unless it is
    /// already.
    async fn accept(db: &dyn Storage, id: &SecretId, node: &str) -> Result<Self> {
        let before = db.secret_id().await?;
        if before.as_ref() != Some(id) {
            db.replace_secret_id(id, node).await?;
        }
        Ok(Self {
            id: id.clone(),
            before,
            under_others: db.tasks_under_other_secrets(id, &OwnerScope::All).await?,
        })
    }
}

impl fmt::Display for SecretAccepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id.as_str();
        match &self.before {
            Some(before) if *before == self.id => writeln!(
                f,
                "the database already accepts the secret with the key id {id}; nothing changed"
            )?,
            Some(before) => writeln!(
                f,
                "the database now accepts the secret with the key id {id} (was {})",
                before.as_str()
            )?,
            None => writeln!(
                f,
                "the database now accepts the secret with the key id {id} (was none)"
            )?,
        }
        writeln!(f, "judge tasks under other secrets: {}", self.under_others)?;
        if self.under_others > 0 {
            writeln!(
                f,
                "  their subjects can't be found by key any more, so DeleteSubject won't reach \
                 them, and repeats of their requests are refused"
            )?;
        }
        writeln!(
            f,
            "every instance on this database needs the same secret file: a running one that has it \
             takes its judges up again without another restart; one with the old file refuses \
             judge calls until it gets the new one and restarts"
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use apollo_domain::privacy::SubjectSecret;
    use apollo_domain::subject::Subject;
    use apollo_domain::task::{RunProfile, Task, TaskKind};
    use apollo_storage::dto::{NewJudge, TaskInput};
    use apollo_storage::testing::{SqliteScratch, SurrealScratch};

    use super::*;

    fn secret(fill: &str) -> SubjectSecret {
        SubjectSecret::from_file_bytes(fill.repeat(32).as_bytes()).unwrap()
    }

    /// Runs `test` on a SQLite database, then on a SurrealDB one.
    async fn on_every_backend(test: impl AsyncFn(&dyn Storage)) {
        let sqlite = SqliteScratch::create().await;
        test(sqlite.store().as_ref()).await;
        if let Some(surreal) = SurrealScratch::create().await {
            let store = surreal.store();
            surreal.remove_after(test(store.as_ref())).await;
        }
    }

    async fn plant_judge(db: &dyn Storage, id: &str, owner: Option<&str>, secret: &SubjectSecret) {
        let task = Task {
            judge: Some("spam".parse().unwrap()),
            ..Task::new(
                id,
                TaskKind::Judge,
                "p1",
                RunProfile::Normal,
                owner.map(Into::into),
            )
        };
        let new = NewJudge {
            subject_key_hash: secret.subject_key_hash("user-1"),
            secret_id: secret.id().clone(),
            deadline: Duration::from_secs(3600),
            refs: Vec::new(),
        };
        let input = TaskInput::new(Subject::default());
        db.create_task(&task, &input, Some(&new), None, None)
            .await
            .unwrap();
    }

    /// Accepts `secret`: the id stored before, and the tasks under others.
    async fn accept(db: &dyn Storage, secret: &SubjectSecret) -> (Option<SecretId>, u64) {
        let accepted = SecretAccepted::accept(db, secret.id(), "n").await.unwrap();
        assert_eq!(accepted.id, *secret.id());
        assert_eq!(db.secret_id().await.unwrap().as_ref(), Some(secret.id()));
        (accepted.before, accepted.under_others)
    }

    #[tokio::test]
    async fn another_secret_replaces_the_stored_one_and_going_back_works() {
        on_every_backend(async |db| {
            let (first, second) = (secret("1"), secret("2"));
            assert_eq!(accept(db, &first).await, (None, 0));

            plant_judge(db, "alices", Some("alice"), &first).await;
            plant_judge(db, "bobs", Some("bob"), &first).await;
            plant_judge(db, "nobodys", None, &first).await;
            plant_judge(db, "deleted", Some("alice"), &first).await;
            db.delete_task("deleted").await.unwrap();
            assert_eq!(accept(db, &second).await, (Some(first.id().clone()), 3));

            plant_judge(db, "later", Some("alice"), &second).await;
            assert_eq!(accept(db, &first).await, (Some(second.id().clone()), 1));
            assert_eq!(accept(db, &first).await, (Some(first.id().clone()), 1));
        })
        .await;
    }

    #[tokio::test]
    async fn accepting_the_stored_secret_again_writes_nothing_to_sqlite() {
        let scratch = SqliteScratch::create().await;
        let db = scratch.store();
        let secret = secret("1");
        accept(db.as_ref(), &secret).await;
        let wal = format!("{}-wal", scratch.path().display());
        let files = || [scratch.path(), Path::new(&wal)].map(|f| std::fs::read(f).unwrap());
        let before = files();
        let again = SecretAccepted::accept(db.as_ref(), secret.id(), "another").await;
        assert_eq!(again.unwrap().before.as_ref(), Some(secret.id()));
        assert!(files() == before, "the database file or its log changed");
    }

    #[tokio::test]
    async fn accepting_the_stored_secret_again_keeps_the_surreal_record() {
        let Some(scratch) = SurrealScratch::create().await else {
            return;
        };
        scratch
            .remove_after(async {
                let db = scratch.store();
                let secret = secret("1");
                accept(db.as_ref(), &secret).await;
                let record = async || -> Option<String> {
                    let read = "SELECT VALUE <string>created_at + ' ' + created_by \
                                FROM ONLY subject_secret:current";
                    let mut response = scratch.client().query(read).await.unwrap();
                    response.take(0).unwrap()
                };
                let before = record().await.unwrap();
                let again = SecretAccepted::accept(db.as_ref(), secret.id(), "another").await;
                assert_eq!(again.unwrap().before.as_ref(), Some(secret.id()));
                assert_eq!(record().await.unwrap(), before);
            })
            .await;
    }

    #[test]
    fn the_report_names_both_ids_and_what_hidden_tasks_mean() {
        let (first, second) = (secret("1"), secret("2"));
        let report = |before: Option<&SubjectSecret>, under_others| {
            SecretAccepted {
                id: second.id().clone(),
                before: before.map(|s| s.id().clone()),
                under_others,
            }
            .to_string()
        };
        let (old, new) = (first.id().as_str(), second.id().as_str());

        let replaced = report(Some(&first), 3);
        assert!(
            replaced.starts_with(&format!(
                "the database now accepts the secret with the key id {new} (was {old})\n\
                 judge tasks under other secrets: 3\n  their subjects can't be found by key"
            )),
            "{replaced}"
        );
        assert!(
            replaced.contains("needs the same secret file"),
            "{replaced}"
        );

        let stored = report(None, 0);
        assert!(stored.contains(&format!("{new} (was none)\n")), "{stored}");
        assert!(!stored.contains("DeleteSubject"), "{stored}");

        let same = report(Some(&second), 0);
        assert!(
            same.contains(&format!("{new}; nothing changed\n")),
            "{same}"
        );
    }
}
