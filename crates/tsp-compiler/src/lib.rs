//! tsp: a TypeScript front end for P models, checked by Snap Pea.
//!
//! `lower` parses a `.ts` model with oxc, enforces the model subset and emits P source with
//! a line map back to the TS. `check` runs Snap Pea's checker on it and maps every result
//! back to TS locations. `report` prints results for people (`human`) and tools (`json`).

pub mod check;
pub mod diag;
pub mod lower;
pub mod report;
pub mod subset;
pub mod ty;
