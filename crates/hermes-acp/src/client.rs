//! Requests of the server to the editor (`session/request_permission`) and the answers
//! they wait for.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

/// The editor on the other side of the connection. Clones share it; a running
/// [`crate::AcpServer`] attaches the output.
#[derive(Clone, Default)]
pub struct AcpClient(Arc<Inner>);

#[derive(Default)]
struct Inner {
    out: Mutex<Option<mpsc::UnboundedSender<Value>>>,
    pending: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    next: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl AcpClient {
    /// Send a request and wait for its `result`. `None`: no connection, the editor
    /// answered with an error, or the connection closed.
    pub async fn request(&self, method: &str, params: Value) -> Option<Value> {
        let id = format!("hermes-{}", self.0.next.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        lock(&self.0.pending).insert(id.clone(), tx);
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let sent = lock(&self.0.out)
            .as_ref()
            .is_some_and(|out| out.send(request).is_ok());
        if !sent {
            lock(&self.0.pending).remove(&id);
        }
        rx.await.ok().filter(|result| !result.is_null())
    }

    pub(crate) fn attach(&self, out: mpsc::UnboundedSender<Value>) {
        *lock(&self.0.out) = Some(out);
    }

    /// Give a response of the editor to the request that waits for it.
    pub(crate) fn resolve(&self, response: &Value) {
        let Some(id) = response.get("id").and_then(Value::as_str) else {
            return;
        };
        if let Some(waiter) = lock(&self.0.pending).remove(id) {
            let _ = waiter.send(response.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// The input ended: nobody can answer any more.
    pub(crate) fn close(&self) {
        *lock(&self.0.out) = None;
        lock(&self.0.pending).clear();
    }
}
