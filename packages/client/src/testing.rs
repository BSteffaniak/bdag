//! A canned transport for tests: answers by operation name.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::{BoxFuture, ClientError, Transport};

/// Serves fixed `data` objects keyed by operation name, and records every
/// request it receives.
#[derive(Debug, Default, Clone)]
pub struct Canned {
    responses: Arc<Mutex<BTreeMap<String, Result<Value, ClientError>>>>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Canned {
    /// An empty transport (every request fails with `NotFound`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer `operation` with `data`.
    #[must_use]
    pub fn with(self, operation: &str, data: Value) -> Self {
        self.set(operation, Ok(data));
        self
    }

    /// Answer `operation` with `result` (replacing any previous answer).
    ///
    /// # Panics
    ///
    /// * If the internal lock is poisoned
    pub fn set(&self, operation: &str, result: Result<Value, ClientError>) {
        self.responses
            .lock()
            .expect("canned responses lock")
            .insert(operation.to_owned(), result);
    }

    /// `(operation name, variables)` of every request so far.
    ///
    /// # Panics
    ///
    /// * If the internal lock is poisoned
    #[must_use]
    pub fn requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().expect("canned requests lock").clone()
    }
}

/// The operation name of a document (`query Foo(...)` → `Foo`).
#[must_use]
pub fn operation_name(document: &str) -> String {
    document
        .split_whitespace()
        .skip_while(|w| !matches!(*w, "query" | "mutation" | "subscription"))
        .nth(1)
        .map_or_default(|n| n.split(['(', '{']).next().unwrap_or(n).to_owned())
}

impl Transport for Canned {
    fn execute(
        &self,
        document: String,
        variables: Value,
    ) -> BoxFuture<'_, Result<Value, ClientError>> {
        let name = operation_name(&document);
        self.requests
            .lock()
            .expect("canned requests lock")
            .push((name.clone(), variables));
        let result = self
            .responses
            .lock()
            .expect("canned responses lock")
            .get(&name)
            .cloned()
            .unwrap_or_else(|| {
                Err(ClientError::NotFound(format!(
                    "no canned response for {name}"
                )))
            });
        Box::pin(async move { result })
    }
}
