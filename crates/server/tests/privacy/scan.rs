//! [`Scan`]: looks for the markers in everything the server shows.

use std::fmt::Debug;

use apollo_client::{Task, TaskEvent, TaskEventType};
use prost::Message;
use tonic::Status;

use crate::marker::{Echo, MARKERS};

/// The leaks found so far.
#[derive(Default)]
pub(crate) struct Scan {
    leaks: Vec<String>,
}

impl Scan {
    /// Looks through `shown`, where only markers of an `allowed` echo may be.
    pub(crate) fn text(&mut self, surface: &str, shown: &str, allowed: &[Echo]) {
        for marker in MARKERS.iter().filter(|m| !allowed.contains(&m.echo)) {
            for (form, text) in marker.forms() {
                let Some(line) = shown.lines().find(|line| line.contains(&text)) else {
                    continue;
                };
                let kind = marker.kind;
                self.leaks
                    .push(format!("{surface}: the {kind}, {form}, in: {line}"));
            }
        }
    }

    /// [`Scan::text`] over bytes, which may also hold a hash as it is.
    fn bytes(&mut self, surface: &str, shown: &[u8], allowed: &[Echo]) {
        self.text(surface, &String::from_utf8_lossy(shown), allowed);
        for marker in MARKERS.iter().filter(|m| !allowed.contains(&m.echo)) {
            let hash = blake3::hash(marker.text.as_bytes());
            if shown.windows(32).any(|bytes| bytes == hash.as_bytes()) {
                let kind = marker.kind;
                self.leaks
                    .push(format!("{surface}: the {kind}, its BLAKE3, in: {shown:?}"));
            }
        }
    }

    /// A reply, as `Debug` prints it and as it is sent.
    pub(crate) fn reply(&mut self, surface: &str, reply: &(impl Message + Debug), echo: &[Echo]) {
        self.text(&format!("{surface}, printed"), &format!("{reply:?}"), echo);
        self.bytes(&format!("{surface}, encoded"), &reply.encode_to_vec(), echo);
    }

    /// A judge's task as its caller gets it, with its metadata.
    pub(crate) fn judge_task(&mut self, surface: &str, task: &Task) {
        self.reply(surface, task, &[Echo::OnTask]);
        assert_shows(surface, &format!("{task:?}"), Echo::OnTask);
    }

    /// A webhook about a judge's task: the passthrough is beside the task, not
    /// on it.
    pub(crate) fn judge_event(&mut self, surface: &str, event: &TaskEvent) {
        self.reply(surface, event, &[Echo::OnTask, Echo::InWebhooks]);
        if event.r#type() == TaskEventType::Finished {
            assert_shows(surface, &format!("{event:?}"), Echo::InWebhooks);
        }
        let task = event.task.as_ref().expect("an event has its task");
        self.judge_task(&format!("{surface}, its task"), task);
    }

    /// A refusal: its message, details and headers.
    pub(crate) fn status(&mut self, surface: &str, status: &Status) {
        self.text(&format!("{surface}, message"), status.message(), &[]);
        self.text(&format!("{surface}, printed"), &format!("{status:?}"), &[]);
        self.bytes(&format!("{surface}, details"), status.details(), &[]);
        for (name, value) in &status.metadata().clone().into_headers() {
            let surface = format!("{surface}, header {name}");
            self.bytes(&surface, value.as_bytes(), &[]);
        }
    }

    /// Fails with every leak found.
    #[track_caller]
    pub(crate) fn assert_clean(&self) {
        let leaks = self.leaks.join("\n");
        assert!(self.leaks.is_empty(), "shown by the server:\n{leaks}");
    }
}

/// Asserts that every marker of `echo` came back, so a scan that found nothing
/// else looked at something.
#[track_caller]
pub(crate) fn assert_shows(surface: &str, shown: &str, echo: Echo) {
    for marker in MARKERS.iter().filter(|marker| marker.echo == echo) {
        let kind = marker.kind;
        assert!(
            shown.contains(marker.text),
            "{surface}: no {kind} in: {shown}"
        );
    }
}

#[test]
fn a_leak_is_named_by_its_kind_and_surface_with_its_line() {
    for marker in &MARKERS {
        for (form, text) in marker.forms() {
            let mut scan = Scan::default();
            scan.text("the log", &format!("before\na {text} b\nafter"), &[]);
            let kind = marker.kind;
            let named = format!("the log: the {kind}, {form}, in: a {text} b");
            assert!(scan.leaks.contains(&named), "{named}: {:?}", scan.leaks);

            let mut scan = Scan::default();
            scan.text("the log", &text, &[marker.echo]);
            assert_eq!(scan.leaks, [""; 0]);
        }
        let mut scan = Scan::default();
        let hash = blake3::hash(marker.text.as_bytes());
        scan.bytes("a reply", hash.as_bytes(), &[]);
        assert_eq!(scan.leaks.len(), 1, "{}", marker.kind);
    }
}
