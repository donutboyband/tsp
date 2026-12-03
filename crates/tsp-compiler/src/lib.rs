//! TSP: write P-semantics models in TypeScript and check them with TSP's native engine.
//!
//! `lower` parses a `.ts` model with oxc, enforces the model subset and lowers it to a typed
//! program (`ir`). `native` checks that program by running many schedules of each test and
//! maps every result back to TS locations; `check` holds the options and reports. `p`
//! prints the program as P source with a line map back to the TS, for reading or for use
//! with P's own tools. `report` prints results for people (`human`) and tools (`json`).

pub mod check;
pub mod diag;
pub mod ir;
pub mod lower;
pub mod native;
pub mod p;
pub mod report;
pub mod subset;
pub mod ty;
