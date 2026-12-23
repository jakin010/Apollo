use clap::Subcommand;

use super::try_args::TryArgs;

#[derive(Subcommand)]
pub(in crate::cli) enum JudgeCmd {
    /// Judge the subjects of a local file, and their media files, without a
    /// server and without storing anything in the configured database. Exits 1
    /// when a subject could not be judged.
    Try(TryArgs),
}

impl JudgeCmd {
    pub(in crate::cli) fn run(self) -> anyhow::Result<()> {
        let Self::Try(args) = self;
        args.run()
    }
}
