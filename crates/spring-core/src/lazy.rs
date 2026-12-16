//! Deferred injection: `Lazy<T>` breaks construction cycles.
//!
//! An injection point typed `spring::Lazy<Arc<T>>` does not resolve its
//! target during bean construction. The generated factory instead hands the
//! container a *fill step*, which runs once every bean exists (the end of
//! `Container::refresh`) and drops the resolved dependency into the slot.
//! Construction cycles stay legal as long as every edge across the cycle is
//! lazy; the generator enforces this (see the codegen `E0230` diagnostics).
//!
//! `Lazy::get()` stays `None` until the fill phase runs — in particular
//! during `#[post_construct]`, which executes while beans are still being
//! created. From runners and servers onward the slot is always filled.
//!
//! The slot is a [`std::sync::OnceLock`]: filling never blocks (it happens
//! synchronously during refresh, before any runner or server runs), so async
//! code can call `get()` across `.await` points without extra primitives.

use std::sync::{Arc, OnceLock};

use crate::{Container, SpringResult};

/// A deferred injection handle. Clone it freely: every clone shares the slot
/// and sees the same resolved value.
pub struct Lazy<T: ?Sized + Send + Sync> {
    slot: Arc<OnceLock<Arc<T>>>,
}

impl<T: ?Sized + Send + Sync> Clone for Lazy<T> {
    fn clone(&self) -> Self {
        Self {
            slot: self.slot.clone(),
        }
    }
}

impl<T: ?Sized + Send + Sync> Lazy<T> {
    /// The resolved dependency once the wiring phase filled it; `None`
    /// during bean construction and `#[post_construct]`.
    pub fn get(&self) -> Option<&Arc<T>> {
        self.slot.get()
    }

    /// Whether the fill phase already resolved this slot.
    pub fn is_filled(&self) -> bool {
        self.slot.get().is_some()
    }

    /// The resolved dependency, failing with a descriptive error when the
    /// wiring never filled it (e.g. called before refresh finished).
    pub fn expect_get(&self, owner: &str) -> SpringResult<&Arc<T>> {
        self.slot
            .get()
            .ok_or_else(|| crate::SpringError::BeanState {
                name: owner.to_string(),
                message: "lazy dependency accessed before the wiring phase filled it".to_string(),
            })
    }
}

impl<T: ?Sized + Send + Sync> std::fmt::Debug for Lazy<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lazy")
            .field("filled", &self.is_filled())
            .finish()
    }
}

/// The producer half of a [`Lazy`]: the generated factory keeps it, and the
/// deferred fill step moves the resolved dependency in.
pub struct PendingSlot<T: ?Sized + Send + Sync> {
    slot: Arc<OnceLock<Arc<T>>>,
}

impl<T: ?Sized + Send + Sync> PendingSlot<T> {
    /// Stores the resolved dependency. Dropping a pending slot without
    /// filling is harmless (the [`Lazy`] handle simply stays empty).
    pub fn fill(self, value: Arc<T>) {
        let _ = self.slot.set(value);
    }
}

/// Creates a [`Lazy`] handle together with its [`PendingSlot`]. Generated
/// factories call this for every `Lazy<Arc<T>>` injection point.
pub fn pending<T: ?Sized + Send + Sync>() -> (Lazy<T>, PendingSlot<T>) {
    let slot = Arc::new(OnceLock::new());
    (Lazy { slot: slot.clone() }, PendingSlot { slot })
}

/// A deferred fill step registered by a generated factory and executed at
/// the end of [`Container::refresh`], once every bean exists.
pub type LazyFill = Box<dyn FnOnce(&Container) -> SpringResult<()> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    trait Greeter: Send + Sync {
        fn greet(&self) -> String;
    }

    struct English;
    impl Greeter for English {
        fn greet(&self) -> String {
            "hi".to_string()
        }
    }

    #[test]
    fn pending_slot_fills_the_lazy_handle() {
        let (lazy, pending) = pending::<dyn Greeter>();
        assert!(!lazy.is_filled());
        assert!(lazy.get().is_none());
        pending.fill(Arc::new(English));
        assert!(lazy.is_filled());
        assert_eq!(lazy.get().unwrap().greet(), "hi");

        // Clones share the slot.
        let clone = lazy.clone();
        assert_eq!(clone.get().unwrap().greet(), "hi");
    }

    #[test]
    fn expect_get_reports_unfilled_slots() {
        let (lazy, _pending) = pending::<dyn Greeter>();
        let outcome = lazy.expect_get("owner");
        assert!(outcome.is_err());
        let error = match outcome {
            Err(error) => error,
            Ok(_) => unreachable!("covered above"),
        };
        assert!(error.to_string().contains("owner"), "{error}");
    }
}
