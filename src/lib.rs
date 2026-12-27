//! Shows what grew on a disk since a moment in the past, also when nothing was
//! recorded at that moment.
#![deny(unsafe_code)]

pub mod cli;
mod compare;
mod estimate;
mod json;
mod look;
mod past;
mod place;
mod progress;
mod report;
mod rows;
mod scan;
mod snapshot;
mod store;
mod system;
mod text;
mod tree;
mod when;
