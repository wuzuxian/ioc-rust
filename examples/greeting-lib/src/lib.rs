//! A library crate that exports generated bean metadata for applications.

pub mod generated;
pub mod repository;

pub use repository::{GreetingRepository, InMemoryGreetingRepository};
