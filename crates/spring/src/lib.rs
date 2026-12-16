//! Facade crate: one dependency for applications built with the Rust Spring
//! framework. Re-exports the runtime, the metadata-only annotations and a
//! generated-code-friendly prelude.

pub use spring_core::*;
pub use spring_macros::*;

pub mod prelude {
    pub use spring_core::prelude::*;
    pub use spring_macros::{
        after, after_returning, after_throwing, around, aspect, autowired, bean, before, component,
        conditional, config_properties, configuration, controller, lazy, order, pointcut,
        post_construct, pre_destroy, primary, repository, scope, service, SpringBean,
    };
}
