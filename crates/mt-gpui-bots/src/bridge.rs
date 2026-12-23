//! Tokio runtime + flume channel to the GPUI UI thread.
//!
//! Delegates to [`mt_gpui_ui::bridge::AsyncBridge`].

pub use mt_gpui_ui::bridge::{AsyncBridge as BotsBridge, BridgeError, BridgePump};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_queues_results_for_the_ui_pump() {
        let bridge = BotsBridge::<u32>::new().unwrap();
        let tx = bridge.sender();
        bridge
            .spawn(async move {
                tx.send(7).unwrap();
            })
            .unwrap();
        let pump = bridge.pump_handle();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let got = rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), pump.recv())
                .await
                .unwrap()
                .unwrap()
        });
        assert_eq!(got, 7);
    }

    #[test]
    fn close_wakes_parked_pump_and_rejects_later_sends() {
        let bridge = BotsBridge::<u32>::new().unwrap();
        let pump = bridge.pump_handle();
        bridge.close();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let got = rt.block_on(async { pump.recv().await });
        assert_eq!(got, Err(BridgeError::Closed));
        assert_eq!(bridge.send(1), Err(BridgeError::Closed));
        assert!(bridge.handle().is_err());
    }

    #[test]
    fn pump_drains_queued_messages_synchronously() {
        let bridge = BotsBridge::<u32>::new().unwrap();
        bridge.send(1).unwrap();
        bridge.send(2).unwrap();
        assert_eq!(bridge.pump(), vec![1, 2]);
    }
}
