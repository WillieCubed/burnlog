//! Requests that are still being computed. Identical requests share one computation, and a
//! computation stops once every browser waiting for it has gone.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::{Result, anyhow};
use axum::body::Bytes;
use tokio::sync::watch;

use crate::response_cache::CacheKey;

/// Sets its flag when dropped. A handler holds one, and axum drops the handler when its browser
/// disconnects.
#[derive(Default)]
pub(crate) struct CancelOnDrop(Arc<AtomicBool>);

impl CancelOnDrop {
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Run `compute` on a blocking thread and set its flag if the returned future is dropped first.
pub(crate) async fn run_cancellable<T, F>(compute: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&Arc<AtomicBool>) -> Result<T> + Send + 'static,
{
    let cancel = CancelOnDrop::default();
    let flag = cancel.flag();
    tokio::task::spawn_blocking(move || compute(&flag)).await?
}

/// `None` until the computation ends. The error is text because every waiter receives a copy.
type Outcome = Option<Result<Bytes, String>>;

/// Held by the waiters only, so the last one to leave drops it and cancels the computation.
struct Flight {
    outcome: watch::Receiver<Outcome>,
    _cancel: CancelOnDrop,
}

/// A response is shared only within one cache generation, so a request made after a refresh never
/// joins a computation that started before it.
type FlightKey = (CacheKey, u64);

#[derive(Default)]
pub(crate) struct InFlight {
    flights: Mutex<HashMap<FlightKey, Weak<Flight>>>,
}

impl InFlight {
    /// Join the running computation for `key`, or start `compute` when there is none.
    pub(crate) async fn run<F>(&self, key: FlightKey, compute: F) -> Result<Bytes>
    where
        F: FnOnce(&Arc<AtomicBool>) -> Result<Bytes> + Send + 'static,
    {
        let flight = self.join_or_start(key, compute);
        let mut outcome = flight.outcome.clone();
        let done = outcome
            .wait_for(Option::is_some)
            .await
            .map_err(|_| anyhow!("the request stopped unexpectedly"))?;
        match done.as_ref() {
            Some(Ok(body)) => Ok(body.clone()),
            Some(Err(message)) => Err(anyhow!(message.clone())),
            None => Err(anyhow!("the request stopped unexpectedly")),
        }
    }

    fn join_or_start<F>(&self, key: FlightKey, compute: F) -> Arc<Flight>
    where
        F: FnOnce(&Arc<AtomicBool>) -> Result<Bytes> + Send + 'static,
    {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        flights.retain(|_, flight| flight.strong_count() > 0);
        if let Some(flight) = flights.get(&key).and_then(Weak::upgrade) {
            return flight;
        }
        let (sender, outcome) = watch::channel(None);
        let cancel = CancelOnDrop::default();
        let flag = cancel.flag();
        tokio::task::spawn_blocking(move || {
            let result = compute(&flag).map_err(|e| e.to_string());
            sender.send_replace(Some(result));
        });
        let flight = Arc::new(Flight {
            outcome,
            _cancel: cancel,
        });
        flights.insert(key, Arc::downgrade(&flight));
        flight
    }

    #[cfg(test)]
    pub(crate) fn waiters(&self) -> usize {
        let flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        flights.values().map(Weak::strong_count).sum()
    }
}
