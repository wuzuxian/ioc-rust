//! A library crate that exports generated bean metadata for applications.

pub mod farewell;
pub mod generated;
pub mod repository;

pub use farewell::{FarewellRepository, InMemoryFarewellRepository};
pub use repository::{GreetingRepository, InMemoryGreetingRepository};
