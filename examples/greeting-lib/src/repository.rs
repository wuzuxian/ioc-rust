use spring::prelude::*;

pub trait GreetingRepository: Send + Sync {
    fn find_name(&self) -> String;
    /// `SpringResult`-returning method so applications can weave advices
    /// around it across the crate boundary (AOP requires `SpringResult<T>`
    /// so advice errors can propagate).
    fn find_message(&self, whom: &str) -> SpringResult<String>;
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

    fn find_message(&self, whom: &str) -> SpringResult<String> {
        Ok(format!("Welcome, {whom}! Greetings from {}.", self.name))
    }
}
