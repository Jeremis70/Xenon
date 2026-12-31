//! The middle end: semantic analysis and target-independent IRs.

pub mod cast;
pub mod effects;
pub mod ids;
pub mod layout;
pub mod mir;
pub mod ops;
pub mod target;
pub mod thir;
pub mod typecheck;
