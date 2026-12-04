use spring::prelude::*;

pub trait GreetingRepository: Send + Sync {
    fn find_name(&self) -> String;
}

#[repository]
pub struct InMemoryGreetingRepository {
    #[value("greeting.name", default = "Rustacean")]
    pub(crate) name: String,
}

impl GreetingRepository for InMemoryGreetingRepository {
    fn find_name(&self) -> String {
        self.name.clone()
    }
}
