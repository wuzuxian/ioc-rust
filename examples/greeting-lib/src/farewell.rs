use spring::prelude::*;

pub trait FarewellRepository: Send + Sync {
    fn farewell(&self, whom: &str) -> SpringResult<String>;
}

/// Conditionally exported: registered only when `greeting.farewell` exists.
/// Schema 2 carries the condition descriptor, so an application weaving
/// advices around this bean rebuilds the gate in its replacement definition.
#[repository]
#[conditional(property = "greeting.farewell")]
pub struct InMemoryFarewellRepository;

impl FarewellRepository for InMemoryFarewellRepository {
    fn farewell(&self, whom: &str) -> SpringResult<String> {
        Ok(format!("Goodbye, {whom}!"))
    }
}
