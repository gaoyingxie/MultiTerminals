//! Background-work bridge between Tokio and the GPUI UI thread.
//!
//! Delegates to [`mt_gpui_ui::bridge`] so `mt-gpui-app`, `mt-gpui-bots` and
//! `mt-gpui-workflows` share one bridge implementation.

pub use mt_gpui_ui::bridge::{AsyncBridge as TokioBridge, BridgeError, BridgePump};

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn new_bridge() -> TokioBridge<u32> {
        TokioBridge::new().expect("runtime")
    }

    #[test]
    fn send_preserves_fifo_order() {
        let bridge = new_bridge();
        for value in 1..=5 {
            bridge.send(value).unwrap();
        }
        assert_eq!(bridge.pump(), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn pump_drains_once_and_then_is_empty() {
        let bridge = new_bridge();
        bridge.send(10).unwrap();
        bridge.send(20).unwrap();
        assert_eq!(bridge.pump(), vec![10, 20]);
        assert!(bridge.pump().is_empty());
    }

    #[test]
    fn pump_handle_shares_the_same_queue() {
        let bridge = new_bridge();
        let pump = bridge.pump_handle();
        bridge.send(1).unwrap();
        bridge.send(2).unwrap();
        assert_eq!(pump.drain(), vec![1, 2]);
        assert!(pump.drain().is_empty());
    }

    #[test]
    fn send_and_spawn_fail_after_close() {
        let bridge = new_bridge();
        bridge.close();
        assert!(bridge.is_closed());
        assert_eq!(bridge.send(1), Err(BridgeError::Closed));
        assert_eq!(
            bridge.spawn(async { 1u32 }).err(),
            Some(BridgeError::Closed)
        );
        assert_eq!(bridge.handle().err(), Some(BridgeError::Closed));
    }

    #[test]
    fn close_wakes_a_parked_pump() {
        let bridge = new_bridge();
        let pump = bridge.pump_handle();
        let handle = bridge.handle().unwrap();
        // Close from another thread while the pump is parked on `recv`.
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(20));
                bridge.close();
            });
            handle.block_on(pump.recv())
        });
        assert_eq!(result, Err(BridgeError::Closed));
    }

    #[test]
    fn recv_async_returns_a_value_sent_from_another_thread() {
        let bridge = new_bridge();
        let pump = bridge.pump_handle();
        let sender = bridge.sender();
        let handle = bridge.handle().unwrap();
        let deliver = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            sender.send(42).unwrap();
        });
        let value = handle.block_on(pump.recv()).unwrap();
        assert_eq!(value, 42);
        deliver.join().unwrap();
    }

    #[test]
    fn tokio_spawn_runs_the_future_and_delivers_to_the_pump() {
        let bridge = new_bridge();
        let pump = bridge.pump_handle();
        let sender = bridge.sender();
        let task = bridge
            .spawn(async move {
                sender.send(7).unwrap();
                99u32
            })
            .unwrap();
        let handle = bridge.handle().unwrap();
        let value = handle.block_on(async move {
            // Join first, then receive the message it queued.
            let out = task.await.unwrap();
            let received = pump.recv().await.unwrap();
            (out, received)
        });
        assert_eq!(value, (99, 7));
    }

    #[test]
    fn dropping_the_bridge_closes_the_pump() {
        let bridge = new_bridge();
        let pump = bridge.pump_handle();
        let handle = bridge.handle().unwrap();
        // Drop the bridge from another thread while the pump waits, to make
        // sure shutdown signals the parked receiver.
        let dropper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(bridge);
        });
        // The runtime handle keeps the runtime alive just long enough to drive
        // the future; the pump must still observe the close bit.
        let result = handle.block_on(async move { pump.recv().await });
        dropper.join().unwrap();
        assert_eq!(result, Err(BridgeError::Closed));
    }

    #[test]
    fn queued_items_survive_close_until_drained() {
        let bridge = new_bridge();
        let pump = bridge.pump_handle();
        bridge.send(5).unwrap();
        bridge.close();
        assert_eq!(pump.drain(), vec![5]);
        assert!(pump.drain().is_empty());
    }

    #[test]
    fn closed_bridge_reports_error_from_send_clone() {
        let bridge = new_bridge();
        bridge.close();
        assert_eq!(bridge.send_from_clone(3), Err(BridgeError::Closed));
    }

    #[test]
    fn close_is_idempotent() {
        let bridge = new_bridge();
        bridge.close();
        bridge.close();
        assert!(bridge.is_closed());
        assert_eq!(bridge.pump(), Vec::<u32>::new());
    }
}
