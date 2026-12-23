//! Merging of simultaneous requests for the same object.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};

type Map<T> = Mutex<HashMap<String, Shared<BoxFuture<'static, Option<T>>>>>;

/// Operations in progress, by object key.
pub struct Flights<T> {
    running: Arc<Map<T>>,
}

impl<T> Default for Flights<T> {
    fn default() -> Self {
        Self {
            running: Arc::default(),
        }
    }
}

impl<T: Clone + Send + Sync + 'static> Flights<T> {
    /// Joins the running operation with this key or starts `operation`. The second value tells
    /// whether it was started by this call. The result is `None` if the operation panicked.
    ///
    /// The operation runs in its own task: it completes even if all callers are gone.
    pub async fn run(
        &self,
        key: &str,
        operation: impl Future<Output = T> + Send + 'static,
    ) -> (Option<T>, bool) {
        let (flight, started) = {
            let mut running = lock(&self.running);
            match running.get(key) {
                Some(flight) => (flight.clone(), false),
                None => {
                    let finish = Finish {
                        running: self.running.clone(),
                        key: key.to_owned(),
                    };
                    let task = tokio::spawn(async move {
                        let _finish = finish;
                        operation.await
                    });
                    let flight = task.map(|result| result.ok()).boxed().shared();
                    running.insert(key.to_owned(), flight.clone());
                    (flight, true)
                }
            }
        };
        (flight.await, started)
    }
}

/// Unregisters the operation when it ends, even by a panic.
struct Finish<T> {
    running: Arc<Map<T>>,
    key: String,
}

impl<T> Drop for Finish<T> {
    fn drop(&mut self) {
        // The removed value is dropped after the lock is released.
        let _flight = lock(&self.running).remove(&self.key);
    }
}

fn lock<T>(map: &Map<T>) -> MutexGuard<'_, HashMap<String, Shared<BoxFuture<'static, Option<T>>>>> {
    map.lock().unwrap_or_else(PoisonError::into_inner)
}
