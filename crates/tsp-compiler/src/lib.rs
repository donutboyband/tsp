//! tsp: a TypeScript front end for P models, checked by Snap Pea.
//!
//! `lower` parses a `.ts` model with oxc, enforces the model subset and lowers it to a typed
//! program (`ir`), which `p` prints as P source with a line map back to the TS. `check` runs Snap Pea's checker on it and maps every result
//! back to TS locations; with `--engine native`, `native` runs the IR itself instead
//! (experimental). `report` prints results for people (`human`) and tools (`json`).

pub mod check;
pub mod diag;
pub mod ir;
pub mod lower;
pub mod native;
pub mod p;
pub mod report;
pub mod subset;
pub mod ty;
