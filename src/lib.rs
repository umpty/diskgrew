//! Shows what grew on a disk since a moment in the past, also when nothing was
//! recorded at that moment.
#![deny(unsafe_code)]

pub mod cli;
mod estimate;
mod json;
mod place;
mod progress;
mod report;
mod rows;
mod scan;
mod system;
mod text;
mod tree;
mod when;
