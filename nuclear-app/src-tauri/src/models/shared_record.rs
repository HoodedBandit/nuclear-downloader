use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// The live store and journal can pin the same revision without duplicating
/// its strings. Mutation detaches that record and serialization stays flat.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct SharedRecord<T>(Arc<T>);

impl<T> SharedRecord<T> {
    pub(crate) fn share(&self) -> Arc<T> {
        Arc::clone(&self.0)
    }
}

impl<T: Clone> SharedRecord<T> {
    pub(crate) fn snapshot(&self) -> T {
        self.0.as_ref().clone()
    }
}

impl<T> Deref for SharedRecord<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl<T: Clone> DerefMut for SharedRecord<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl<T> From<T> for SharedRecord<T> {
    fn from(value: T) -> Self {
        Self(Arc::new(value))
    }
}
