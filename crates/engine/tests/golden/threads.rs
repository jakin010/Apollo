//! The thread-count runs (F-004/R-34, R-26). candle sizes its CPU pools once
//! per process from `RAYON_NUM_THREADS` and `CANDLE_NUM_THREADS`, so each CPU
//! family runs in two child runs of this test binary, at 1 thread and at
//! more, filtered to the one test. The parent compares the two bit for bit:
//! when they match, one fixture file holds both under the key without a
//! thread count; when they differ, each run has its own file under
//! `+threads=<n>`.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::fixture_file::FixtureFile;
use crate::key::Numerics;

/// Set only in a child run: the file it writes its results to.
pub(crate) const CHILD_OUTPUT: &str = "APOLLO_GOLDEN_CHILD_OUTPUT";

/// What sizes rayon's global pool, and candle's own pool.
const THREAD_VARIABLES: [&str; 2] = ["RAYON_NUM_THREADS", "CANDLE_NUM_THREADS"];

/// A run of one test of this binary in a child process, at a thread count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChildRun {
    pub(crate) threads: usize,
    /// Where the child writes its fixture file.
    pub(crate) output: PathBuf,
}

impl ChildRun {
    pub(crate) fn new(threads: usize, dir: &Path) -> Self {
        Self {
            threads,
            output: dir.join(format!("threads-{threads}.json")),
        }
    }

    /// The runs at 1 thread and at `many` (at least 2), writing into `dir`.
    pub(crate) fn pair(many: usize, dir: &Path) -> [Self; 2] {
        [Self::new(1, dir), Self::new(many.max(2), dir)]
    }

    /// The output file when this process is a child run.
    pub(crate) fn output_from_env() -> Option<PathBuf> {
        std::env::var_os(CHILD_OUTPUT)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    }

    /// The test binary's arguments that run only `test`, in this process's
    /// own output so the parent reads it.
    pub(crate) fn args(test: &str) -> Vec<String> {
        [test, "--exact", "--nocapture", "--test-threads=1"]
            .map(String::from)
            .to_vec()
    }

    pub(crate) fn envs(&self) -> Vec<(&'static str, String)> {
        let mut envs: Vec<(&'static str, String)> = THREAD_VARIABLES
            .iter()
            .map(|name| (*name, self.threads.to_string()))
            .collect();
        envs.push((CHILD_OUTPUT, self.output.to_string_lossy().into_owned()));
        envs
    }

    pub(crate) fn command(&self, exe: &Path, test: &str) -> Command {
        let mut command = Command::new(exe);
        command.args(Self::args(test)).envs(self.envs());
        command
    }

    /// Run `test` of the binary `exe` and read the fixture file it wrote.
    pub(crate) fn run(&self, exe: &Path, test: &str) -> Result<FixtureFile, String> {
        let threads = self.threads;
        let output = self
            .command(exe, test)
            .output()
            .map_err(|e| format!("can't start the {threads}-thread run of `{test}`: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "the {threads}-thread run of `{test}` failed ({}):\n{}{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        if !self.output.exists() {
            return Err(format!(
                "the {threads}-thread run of `{test}` wrote no results: is `{test}` the name of the test that runs it?"
            ));
        }
        FixtureFile::read(&self.output)
            .map_err(|e| format!("the {threads}-thread run of `{test}`: {e}"))
    }
}

/// Whether a family's scores depend on the CPU thread count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ThreadFinding {
    Same,
    /// How the run at more threads differs from the run at 1 ("here" is the
    /// run at more threads).
    Differ(Vec<String>),
}

impl ThreadFinding {
    pub(crate) fn new(one: &FixtureFile, many: &FixtureFile) -> Self {
        let differences = many.differences(one);
        if differences.is_empty() {
            Self::Same
        } else {
            Self::Differ(differences)
        }
    }

    /// The fixture files to settle, from the `runs` of `family`, each keyed
    /// by its child run's `numerics`. Under one key (the key carries no
    /// thread count, F-004 spec §12) the runs must match, and then the first
    /// is settled; runs under two keys are each settled under their own.
    pub(crate) fn files(
        &self, family: &str, runs: [(usize, FixtureFile); 2],
    ) -> Result<Vec<FixtureFile>, String> {
        let [(one_threads, one), (many_threads, many)] = runs;
        if one.numerics != many.numerics {
            return Ok(vec![one, many]);
        }
        match self {
            Self::Same => Ok(vec![one]),
            Self::Differ(_) => Err(format!(
                "`{family}` on `{}` gives other scores at {many_threads} threads than at {one_threads}, \
                 but its numerics carry no thread count: T0 found the thread count doesn't change scores \
                 (F-004 spec §12)",
                one.numerics
            )),
        }
    }

    /// The run's answer to whether the thread count changes scores, and the
    /// differences when it does.
    pub(crate) fn summary(&self, family: &str, key: &Numerics, counts: [usize; 2]) -> String {
        let [one, many] = counts;
        match self {
            Self::Same => format!(
                "thread count: no, `{family}` on `{key}` gives the same scores at {one} and {many} threads"
            ),
            Self::Differ(differences) => {
                let mut summary = format!(
                    "thread count: yes, `{family}` on `{key}` gives other scores at {many} threads (here) than at {one} (in the fixture):"
                );
                for difference in differences {
                    summary.push_str("\n  ");
                    summary.push_str(difference);
                }
                summary
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::{Classification, ModelOutput, Prediction};

    use super::*;
    use crate::fixture_file::{CaseResult, ModelScores};

    fn key() -> Numerics {
        Numerics::Cpu("cpu-aarch64+accelerate-macos25A354".into())
    }

    fn file(score: f32) -> FixtureFile {
        keyed(&key(), score)
    }

    fn keyed(key: &Numerics, score: f32) -> FixtureFile {
        let output = ModelOutput::Classification(Classification {
            predictions: vec![Prediction::new(1, "nsfw", score)],
            ..Classification::default()
        });
        FixtureFile::new(
            key,
            "vit",
            vec![CaseResult {
                name: "image".into(),
                models: vec![ModelScores::new("vit", vec![1], &output)],
            }],
        )
    }

    #[test]
    fn the_pair_runs_one_thread_and_at_least_two() {
        let dir = tempfile::tempdir().unwrap();
        let [one, many] = ChildRun::pair(8, dir.path());
        assert_eq!((one.threads, many.threads), (1, 8));
        assert_eq!(one.output, dir.path().join("threads-1.json"));
        assert_eq!(many.output, dir.path().join("threads-8.json"));
        for few in [0, 1] {
            let [one, many] = ChildRun::pair(few, dir.path());
            assert_eq!((one.threads, many.threads), (1, 2), "{few}");
        }
    }

    #[test]
    fn a_child_run_filters_to_its_test_and_sets_both_thread_variables() {
        let dir = tempfile::tempdir().unwrap();
        let run = ChildRun::new(4, dir.path());
        assert_eq!(
            ChildRun::args("the_vit_case"),
            ["the_vit_case", "--exact", "--nocapture", "--test-threads=1"]
        );
        let output = dir.path().join("threads-4.json");
        assert_eq!(
            run.envs(),
            [
                ("RAYON_NUM_THREADS", "4".to_string()),
                ("CANDLE_NUM_THREADS", "4".to_string()),
                (CHILD_OUTPUT, output.to_string_lossy().into_owned()),
            ]
        );
        let command = run.command(Path::new("golden-bin"), "the_vit_case");
        assert_eq!(command.get_program(), "golden-bin");
        assert_eq!(command.get_args().count(), 4);
        assert_eq!(command.get_envs().count(), 3);
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let path = dir.join("child.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_child_run_reads_the_file_its_child_wrote_with_its_variables() {
        let dir = tempfile::tempdir().unwrap();
        let written = dir.path().join("written.json");
        std::fs::write(&written, file(0.5).to_json()).unwrap();
        let seen = dir.path().join("seen");
        let exe = script(
            dir.path(),
            &format!(
                "printf '%s %s %s' \"$RAYON_NUM_THREADS\" \"$CANDLE_NUM_THREADS\" \"$*\" > '{}'\n\
                 cp '{}' \"${CHILD_OUTPUT}\"",
                seen.display(),
                written.display()
            ),
        );
        let run = ChildRun::new(3, dir.path());
        assert_eq!(run.run(&exe, "the_vit_case").unwrap(), file(0.5));
        assert_eq!(
            std::fs::read_to_string(&seen).unwrap(),
            "3 3 the_vit_case --exact --nocapture --test-threads=1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_child_or_one_that_wrote_nothing_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let run = ChildRun::new(2, dir.path());
        let failing = script(dir.path(), "echo 'the case broke'\nexit 3");
        let error = run.run(&failing, "the_vit_case").unwrap_err();
        assert!(
            error.contains("2-thread run of `the_vit_case` failed"),
            "{error}"
        );
        assert!(error.contains("the case broke"), "{error}");
        let silent = script(dir.path(), "exit 0");
        let error = run.run(&silent, "a_misspelled_test").unwrap_err();
        assert!(error.contains("wrote no results"), "{error}");
        assert!(error.contains("`a_misspelled_test`"), "{error}");
        let garbage = script(dir.path(), &format!("echo nonsense > \"${CHILD_OUTPUT}\""));
        let error = run.run(&garbage, "the_vit_case").unwrap_err();
        assert!(error.contains("isn't a fixture file"), "{error}");
    }

    #[test]
    fn matching_runs_settle_one_file_under_the_key_without_threads() {
        let finding = ThreadFinding::new(&file(0.5), &file(0.5));
        assert_eq!(finding, ThreadFinding::Same);
        let files = finding
            .files("vit", [(1, file(0.5)), (8, file(0.5))])
            .unwrap();
        assert_eq!(files, [file(0.5)]);
        let summary = finding.summary("vit", &key(), [1, 8]);
        assert_eq!(
            summary,
            "thread count: no, `vit` on `cpu-aarch64+accelerate-macos25A354` gives the same scores at 1 and 8 threads"
        );
    }

    #[test]
    fn differing_runs_under_one_key_fail_naming_the_family_and_counts() {
        let finding = ThreadFinding::new(&file(0.5), &file(0.25));
        let ThreadFinding::Differ(differences) = &finding else {
            panic!("{finding:?}");
        };
        assert_eq!(differences.len(), 1, "{differences:?}");
        let error = finding
            .files("vit", [(1, file(0.5)), (8, file(0.25))])
            .unwrap_err();
        assert!(
            error.starts_with(
                "`vit` on `cpu-aarch64+accelerate-macos25A354` gives other scores at 8 threads than at 1"
            ),
            "{error}"
        );
        assert!(error.contains("numerics carry no thread count"), "{error}");
        let summary = finding.summary("vit", &key(), [1, 8]);
        assert!(summary.starts_with("thread count: yes, `vit`"), "{summary}");
        assert!(summary.contains("at 8 threads"), "{summary}");
        assert!(
            summary.contains("\n  case `image`, model `vit`"),
            "{summary}"
        );
    }

    #[test]
    fn runs_under_their_own_thread_keys_settle_each_under_its_key() {
        let one = keyed(&Numerics::Cpu("cpu-aarch64+threads=1".into()), 0.5);
        let many = keyed(&Numerics::Cpu("cpu-aarch64+threads=8".into()), 0.25);
        for finding in [ThreadFinding::new(&one, &many), ThreadFinding::Same] {
            let files = finding
                .files("vit", [(1, one.clone()), (8, many.clone())])
                .unwrap();
            assert_eq!(files, [one.clone(), many.clone()]);
        }
    }

    #[test]
    fn a_case_in_one_run_only_differs() {
        let mut fewer = file(0.5);
        fewer.cases.clear();
        let finding = ThreadFinding::new(&file(0.5), &fewer);
        assert!(matches!(finding, ThreadFinding::Differ(_)), "{finding:?}");
    }
}
