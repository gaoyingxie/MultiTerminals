//! Background-work bridges between worker threads / Tokio and the GPUI UI thread.
//!
//! GPUI entities are `!Send` and must only be mutated on the UI thread, while
//! I/O and backend calls must stay off the foreground frame. This module offers
//! two bridges sharing the exact same [`BridgePump`] receiver contract:
//!
//! - [`AsyncBridge<M>`] — owns a multi-thread Tokio runtime plus an unbounded
//!   flume channel and non-blocking background runtime shutdown on drop.
//! - [`ChannelBridge<M>`] — lightweight flume channel + OS-thread spawner for
//!   synchronous backends that do not need a Tokio runtime.
//! - [`spawn_pump`] — wires a [`BridgePump<M>`] into a GPUI entity via `cx.spawn`.

use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::runtime::{Builder, Handle, Runtime};
use tokio::task::JoinHandle;

/// The bridge was closed explicitly or because its owning handle was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeError {
    Closed,
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BridgeError::Closed => write!(f, "bridge closed"),
        }
    }
}

impl std::error::Error for BridgeError {}

/// Owned receive/wake half of a bridge. Cheap to clone and `'static`, so a GPUI
/// entity can move it into `cx.spawn(async move |this, cx| { ... })`.
#[derive(Clone)]
pub struct BridgePump<M: Send + 'static> {
    rx: flume::Receiver<M>,
    shutdown: flume::Receiver<()>,
    closed: Arc<AtomicBool>,
}

impl<M: Send + 'static> BridgePump<M> {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Drain everything currently queued without blocking.
    pub fn drain(&self) -> Vec<M> {
        let mut out = Vec::new();
        while let Ok(item) = self.rx.try_recv() {
            out.push(item);
        }
        out
    }

    /// Wait for the next item, or [`BridgeError::Closed`] once the bridge is
    /// closed and empty. Already-queued items remain deliverable after `close()`.
    pub async fn recv(&self) -> Result<M, BridgeError> {
        if let Ok(item) = self.rx.try_recv() {
            return Ok(item);
        }
        if self.is_closed() {
            return Err(BridgeError::Closed);
        }
        let recv = self.rx.recv_async();
        let shutdown = self.shutdown.recv_async();
        tokio::pin!(recv);
        tokio::pin!(shutdown);
        tokio::select! {
            biased;
            _ = &mut shutdown => match self.rx.try_recv() {
                Ok(item) => Ok(item),
                Err(_) => Err(BridgeError::Closed),
            },
            result = &mut recv => result.map_err(|_| BridgeError::Closed),
        }
    }

    /// Alias for [`BridgePump::recv`] kept for ergonomics in `cx.spawn` loops.
    pub async fn recv_async(&self) -> Result<M, BridgeError> {
        self.recv().await
    }
}

/// Spawn a GPUI foreground task that pumps messages from `pump` into `cx`'s
/// entity until the bridge closes or the entity is dropped.
pub fn spawn_pump<V, M, F>(
    pump: BridgePump<M>,
    cx: &mut gpui::Context<V>,
    mut on_message: F,
) -> gpui::Task<()>
where
    V: 'static,
    M: Send + 'static,
    F: FnMut(&mut V, M, &mut gpui::Context<V>) + 'static,
{
    cx.spawn(async move |this, cx| {
        while let Ok(msg) = pump.recv().await {
            let alive = this
                .update(cx, |view, cx| on_message(view, msg, cx))
                .is_ok();
            if !alive {
                break;
            }
        }
    })
}

/// Tokio runtime + unbounded flume channel to the GPUI UI thread.
pub struct AsyncBridge<M: Send + 'static> {
    runtime: Option<Runtime>,
    tx: flume::Sender<M>,
    rx: flume::Receiver<M>,
    shutdown_tx: flume::Sender<()>,
    shutdown_rx: flume::Receiver<()>,
    closed: Arc<AtomicBool>,
}

impl<M: Send + 'static> AsyncBridge<M> {
    /// Build a 2-worker Tokio runtime named `"mt-gpui-bridge"` and an unbounded channel.
    pub fn new() -> Result<Self, String> {
        Self::with_name("mt-gpui-bridge", 2)
    }

    /// Build a Tokio bridge with a custom worker thread name and worker count.
    pub fn with_name(thread_name: &str, worker_threads: usize) -> Result<Self, String> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(worker_threads.max(1))
            .thread_name(thread_name)
            .enable_all()
            .build()
            .map_err(|e| format!("failed to start tokio runtime: {e}"))?;
        let (tx, rx) = flume::unbounded();
        let (shutdown_tx, shutdown_rx) = flume::unbounded();
        Ok(Self {
            runtime: Some(runtime),
            tx,
            rx,
            shutdown_tx,
            shutdown_rx,
            closed: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Build a closed bridge without starting a Tokio runtime (graceful fallback).
    pub fn closed() -> Self {
        let (tx, rx) = flume::unbounded();
        let (shutdown_tx, shutdown_rx) = flume::unbounded();
        let _ = shutdown_tx.try_send(());
        Self {
            runtime: None,
            tx,
            rx,
            shutdown_tx,
            shutdown_rx,
            closed: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Cloneable sender safe to move into background tasks.
    pub fn sender(&self) -> flume::Sender<M> {
        self.tx.clone()
    }

    /// Owned pump handle for an async GPUI wake loop.
    pub fn pump_handle(&self) -> BridgePump<M> {
        BridgePump {
            rx: self.rx.clone(),
            shutdown: self.shutdown_rx.clone(),
            closed: Arc::clone(&self.closed),
        }
    }

    /// Tokio runtime handle for spawning futures from the UI thread.
    pub fn handle(&self) -> Result<Handle, BridgeError> {
        if self.is_closed() {
            return Err(BridgeError::Closed);
        }
        self.runtime
            .as_ref()
            .map(|rt| rt.handle().clone())
            .ok_or(BridgeError::Closed)
    }

    /// Spawn a future on the owned Tokio runtime.
    pub fn spawn<F>(&self, future: F) -> Result<JoinHandle<F::Output>, BridgeError>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        if self.is_closed() {
            return Err(BridgeError::Closed);
        }
        let runtime = self.runtime.as_ref().ok_or(BridgeError::Closed)?;
        Ok(runtime.spawn(future))
    }

    /// Queue an item for the UI thread.
    pub fn send(&self, item: M) -> Result<(), BridgeError> {
        if self.is_closed() {
            return Err(BridgeError::Closed);
        }
        self.tx.send(item).map_err(|_| BridgeError::Closed)
    }

    /// Queue an item through the bridge's sender (alias kept for compatibility).
    pub fn send_from_clone(&self, item: M) -> Result<(), BridgeError> {
        self.send(item)
    }

    /// Drain everything queued for the UI thread without blocking.
    pub fn pump(&self) -> Vec<M> {
        self.pump_handle().drain()
    }

    /// Close the bridge: reject new work and wake any parked async pump.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.shutdown_tx.try_send(());
        }
    }
}

impl<M: Send + 'static> Drop for AsyncBridge<M> {
    fn drop(&mut self) {
        self.close();
        if let Some(runtime) = self.runtime.take() {
            // Background shutdown ensures window close never blocks on slow I/O.
            runtime.shutdown_background();
        }
    }
}

/// Lightweight channel-only bridge (no Tokio runtime) for synchronous backends
/// that dispatch work on short-lived OS worker threads.
#[derive(Clone)]
pub struct ChannelBridge<M: Send + 'static> {
    tx: flume::Sender<M>,
    rx: flume::Receiver<M>,
    shutdown_tx: flume::Sender<()>,
    shutdown_rx: flume::Receiver<()>,
    closed: Arc<AtomicBool>,
}

impl<M: Send + 'static> ChannelBridge<M> {
    pub fn new() -> Self {
        let (tx, rx) = flume::unbounded();
        let (shutdown_tx, shutdown_rx) = flume::unbounded();
        Self {
            tx,
            rx,
            shutdown_tx,
            shutdown_rx,
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn pump(&self) -> BridgePump<M> {
        BridgePump {
            rx: self.rx.clone(),
            shutdown: self.shutdown_rx.clone(),
            closed: Arc::clone(&self.closed),
        }
    }

    pub fn sender(&self) -> flume::Sender<M> {
        self.tx.clone()
    }

    pub fn send(&self, item: M) -> Result<(), BridgeError> {
        if self.is_closed() {
            return Err(BridgeError::Closed);
        }
        self.tx.send(item).map_err(|_| BridgeError::Closed)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.shutdown_tx.try_send(());
        }
    }

    /// Run a blocking closure on a named OS worker thread and send its output
    /// back through the channel. Returns `false` if closed or thread spawn fails.
    pub fn spawn_thread<F>(&self, thread_name: &str, work: F) -> bool
    where
        F: FnOnce() -> M + Send + 'static,
    {
        if self.is_closed() {
            return false;
        }
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                let outcome = work();
                let _ = tx.send(outcome);
            })
            .is_ok()
    }
}

impl<M: Send + 'static> Default for ChannelBridge<M> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn async_bridge_preserves_fifo_and_drains_once() {
        let bridge = AsyncBridge::<u32>::new().expect("runtime");
        for v in 1..=5 {
            bridge.send(v).unwrap();
        }
        assert_eq!(bridge.pump(), vec![1, 2, 3, 4, 5]);
        assert!(bridge.pump().is_empty());
    }

    #[test]
    fn async_bridge_close_wakes_parked_pump_and_rejects_new_work() {
        let bridge = AsyncBridge::<u32>::with_name("mt-ui-test-bridge", 1).expect("runtime");
        let pump = bridge.pump_handle();
        let handle = bridge.handle().unwrap();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(20));
                bridge.close();
            });
            handle.block_on(pump.recv())
        });
        assert_eq!(result, Err(BridgeError::Closed));
        assert!(bridge.is_closed());
        assert_eq!(bridge.send(1), Err(BridgeError::Closed));
        assert_eq!(bridge.send_from_clone(2), Err(BridgeError::Closed));
        assert_eq!(bridge.spawn(async { 1u32 }).err(), Some(BridgeError::Closed));
        assert_eq!(bridge.handle().err(), Some(BridgeError::Closed));
        // Close is idempotent.
        bridge.close();
        assert!(bridge.is_closed());
    }

    #[test]
    fn async_bridge_spawn_and_queued_items_survive_close() {
        let bridge = AsyncBridge::<u32>::new().expect("runtime");
        let tx = bridge.sender();
        let pump = bridge.pump_handle();
        let handle = bridge.handle().unwrap();
        let task = bridge
            .spawn(async move {
                tx.send(7).unwrap();
                42u32
            })
            .unwrap();
        let (out, got) = handle.block_on(async move {
            let out = task.await.unwrap();
            let got = pump.recv().await.unwrap();
            (out, got)
        });
        assert_eq!((out, got), (42, 7));

        bridge.send(99).unwrap();
        bridge.close();
        assert_eq!(bridge.pump(), vec![99]);
        assert!(bridge.pump().is_empty());
    }

    #[test]
    fn channel_bridge_delivers_worker_result_and_respects_close() {
        let bridge = ChannelBridge::<u32>::new();
        let pump = bridge.pump();
        assert!(bridge.spawn_thread("mt-ui-worker-test", || 123));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let got = rt
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), pump.recv_async())
                    .await
                    .unwrap()
            })
            .unwrap();
        assert_eq!(got, 123);

        bridge.close();
        assert!(pump.is_closed());
        assert!(!bridge.spawn_thread("mt-ui-worker-closed", || 1));
        assert_eq!(rt.block_on(pump.recv()), Err(BridgeError::Closed));
    }
}
