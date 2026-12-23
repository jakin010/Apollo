//! Where a task's results live: the `Unit` a step runs over (a part or a
//! named field), and the `Slot` of one step's run on it.

mod slot;
mod unit;

#[cfg(test)]
mod tests;

pub use slot::Slot;
pub use unit::Unit;
