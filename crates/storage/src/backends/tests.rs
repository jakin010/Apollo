//! The rule of the line, over the sources of both backends: a task has a claim
//! exactly while it is `processing`, and one statement changes both.

use std::path::Path;

/// How a statement keeps the rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keeps {
    /// It writes a claim and the state `processing`.
    Takes,
    /// It writes a claim over that of a task that is `processing`.
    Moves,
    /// It removes the claim and writes another state.
    Clears,
    /// It ends a task that is `processing`, whose claim stays.
    Ends,
    /// It writes the state that goes with the claim it writes or finds.
    Both,
}

/// Every statement that writes the claim or the state of a task, by its file
/// and the constant, macro or function it is in. A new one goes here once it
/// keeps the rule.
const WRITERS: [(&str, &str, Keeps); 14] = [
    // `take` and `take_to_end`.
    ("sqlite/line.rs", "take", Keeps::Takes),
    ("sqlite/line.rs", "FREE", Keeps::Clears),
    ("sqlite/line.rs", "MOVE_CLAIM", Keeps::Moves),
    ("sqlite/schema.rs", "CONVERT_UNFINISHED", Keeps::Both),
    ("sqlite/task.rs", "SET_TOMBSTONE", Keeps::Clears),
    ("sqlite/task.rs", "store_task", Keeps::Both),
    ("sqlite/task.rs", "finish_task", Keeps::Ends),
    ("surreal/line.rs", "take", Keeps::Takes),
    ("surreal/line.rs", "FREE", Keeps::Clears),
    ("surreal/line.rs", "MOVE_CLAIM", Keeps::Moves),
    ("surreal/schema.rs", "CONVERT", Keeps::Both),
    ("surreal/task.rs", "CREATE_TASK", Keeps::Both),
    ("surreal/task.rs", "ENTOMB_TASK", Keeps::Clears),
    ("surreal/task.rs", "FINISH_TASK", Keeps::Ends),
];

/// What a constant, macro or function of a source says in its strings, in one
/// line, the macros of its file filled in.
fn sql_of_items(source: &str) -> Vec<(String, String)> {
    let mut items: Vec<(String, String)> = Vec::new();
    for line in source.lines() {
        let line = line.split("// ").next().unwrap_or_default();
        if let Some(name) = item_name(line) {
            items.push((name.to_string(), String::new()));
        }
        if let Some((_, text)) = items.last_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    let macros: Vec<(String, String)> = items
        .iter()
        .map(|(name, text)| (format!("{name}!()"), format!("\"{}\"", strings(text))))
        .collect();
    let mut filled = Vec::new();
    for (name, mut text) in items {
        for (call, says) in &macros {
            text = text.replace(call, says);
        }
        let says = strings(&text);
        filled.push((name, says.split_whitespace().collect::<Vec<_>>().join(" ")));
    }
    filled
}

fn item_name(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace().skip_while(|word| {
        word.starts_with("pub") || matches!(*word, "async" | "const") && line.contains("fn ")
    });
    let name = match words.next()? {
        "const" | "fn" | "macro_rules!" => words.next()?,
        _ => return None,
    };
    name.split(|c: char| c != '_' && !c.is_alphanumeric())
        .next()
}

/// The strings of the Rust code `text`, one after the other.
fn strings(text: &str) -> String {
    let mut found = String::new();
    let mut chars = text.chars();
    let mut inside = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' if inside => found.extend(chars.next().filter(|c| !c.is_whitespace())),
            '"' => inside = !inside,
            c if inside => found.push(c),
            _ => {}
        }
    }
    found
}

/// The assignments to a row of `tasks` in `sql`: what is between a `SET` and
/// the end of its clause, and a list of assignments without a `SET`.
fn assignments(sql: &str) -> String {
    // The first word is assigned, not asked for.
    if sql.starts_with("state = ") && sql.split(' ').nth(2).is_some_and(|to| to.ends_with(',')) {
        return format!(" {sql},");
    }
    let mut found = String::new();
    for (at, _) in sql.match_indices(" SET ") {
        // An upsert names its table in front of the insert.
        let before = sql[..at].trim_end_matches("DO UPDATE");
        let target = ["INSERT INTO ", "UPDATE ", "UPSERT ", "CREATE "]
            .iter()
            .filter_map(|verb| Some(before.rfind(verb)? + verb.len()))
            .max()
            .map_or("", |start| &before[start..]);
        let target = target.split_whitespace().next().unwrap_or_default();
        // A variable may stand for a task.
        if !(target.contains("tasks") || target.starts_with('$')) {
            continue;
        }
        let clause = &sql[at + " SET ".len()..];
        let end = [" WHERE ", " RETURN", ";"]
            .iter()
            .filter_map(|end| clause.find(end))
            .min();
        found.push(' ');
        found.push_str(&clause[..end.unwrap_or(clause.len())]);
        found.push(',');
    }
    found
}

/// How the statements of an item keep the rule; `None` when they write neither
/// claim nor state, `Err` when they break it.
fn keeps(sql: &str) -> Option<Result<Keeps, String>> {
    if sql.contains("INSERT INTO tasks ") {
        return Some(Ok(Keeps::Both));
    }
    let set = assignments(sql);
    // A comma in front, or a condition on the column would count too.
    let list = format!(",{set}");
    let assigned = |column: &str| list.split(&format!(", {column} = ")).nth(1);
    let (state, claim) = (assigned("state"), assigned("claim"));
    let held = sql.contains("state = 'processing'") || sql.contains(".state != 'processing'");
    let found = match (claim, state) {
        (None, None) => return None,
        (Some(claim), Some(state)) if claim.starts_with("NULL") || claim.starts_with("NONE") => {
            (state.starts_with('\'') && !state.starts_with("'processing'")).then_some(Keeps::Clears)
        }
        (Some(_), Some(state)) if state.starts_with("'processing'") => Some(Keeps::Takes),
        // Bound with the lease.
        (Some(_), Some(state)) => state.starts_with("$state").then_some(Keeps::Both),
        (Some(claim), None) => (held && !claim.starts_with("NULL") && !claim.starts_with("NONE"))
            .then_some(Keeps::Moves),
        (None, Some(state))
            if state.starts_with("IF claim") || state.starts_with("CASE WHEN claim") =>
        {
            Some(Keeps::Both)
        }
        (None, Some(_)) => held.then_some(Keeps::Ends),
    };
    Some(found.ok_or_else(|| set.clone()))
}

#[test]
fn the_store_has_no_way_to_hold_a_waiting_task() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/backends");
    let mut found = Vec::new();
    for backend in ["sqlite", "surreal"] {
        for entry in std::fs::read_dir(sources.join(backend)).unwrap() {
            let path = entry.unwrap().path();
            let file = path.file_name().unwrap().to_string_lossy();
            if path.is_dir() || file == "tests.rs" {
                continue;
            }
            let file = format!("{backend}/{file}");
            for (item, sql) in sql_of_items(&std::fs::read_to_string(&path).unwrap()) {
                match keeps(&sql) {
                    None => {}
                    Some(Ok(keeps)) => found.push((file.clone(), item, keeps)),
                    Some(Err(set)) => panic!("{file}: `{item}` breaks the rule: {set}"),
                }
            }
        }
    }
    let mut listed = WRITERS.map(|(file, item, keeps)| (file.to_string(), item.to_string(), keeps));
    listed.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    found.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    assert_eq!(found, listed);
}
