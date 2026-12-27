//! Taking work from the line in the database.
//!
//! - `fixture` — a line of tasks, and what the line asks its main
//! - `takes`   — which task a free slot gets, and what becomes of its slot
//! - `alone`   — a task with a counted crash
//! - `bounds`  — where each look starts
//! - `can_run` — whether a main can run a task, and what it reads for that

mod alone;
mod bounds;
mod can_run;
mod fixture;
mod takes;
