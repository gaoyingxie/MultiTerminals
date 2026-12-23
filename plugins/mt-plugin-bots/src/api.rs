//! Plugin lifecycle entry points for `mt-plugin-bots`.
//!
//! Callers access the initialized [`BotsService`] directly via [`service()`]
//! rather than hopping through per-method forwarding wrappers.

use crate::hooks::*;
use crate::*;

/// Initialize the global [`BotsService`], write `mt-bot.mjs` into `data_dir`, load
/// persisted stores, and start the background scheduler thread.
///
/// The pi extensions Bots needs (`pi-bot.ts`, `pi-readonly-gate.ts`) are deployed by
/// `pi_ext`, together with every other part a chat loads.
pub fn init(
    data_dir: PathBuf,
    http_url: String,
    http_token: String,
    mt_bot_mjs: &str,
    enabled: bool,
) {
    if let Err(e) = store::atomic_write(&data_dir.join("mt-bot.mjs"), mt_bot_mjs.as_bytes()) {
        log("bots", "failed to write mt-bot.mjs", Some(&e));
    }

    let runner: Arc<dyn AutomationRunner> = Arc::new(BotsAutomationRunner);
    let svc = BotsService::new_internal(data_dir, http_url, http_token, runner, false, enabled);
    let weak = Arc::downgrade(&svc);
    if enabled {
        let handle = SchedulerHandle::start(
            Weak::clone(&weak),
            Arc::clone(&svc.shutdown_flag),
            Arc::clone(&svc.shutdown_wake),
        );
        *svc.scheduler.lock_or_recover() = Some(handle);
    }

    mt_host::host_spi::register_chat_hook(Arc::new(BotsChatSessionHook {
        svc: Weak::clone(&weak),
    }));
    mt_host::host_spi::register_http_extension(Arc::new(BotsHttpExtension {
        svc: Weak::clone(&weak),
    }));
    mt_host::host_spi::register_orch_item_hook(Arc::new(BotsOrchItemHook { svc: weak }));

    if GLOBAL.set(svc).is_err() {
        log("bots", "bots::init called more than once; ignoring", None);
    }
}

pub fn set_enabled(enabled: bool) {
    if let Some(svc) = GLOBAL.get() {
        svc.set_enabled(enabled);
    }
}

pub fn is_enabled() -> bool {
    GLOBAL.get().is_some_and(|svc| svc.is_enabled())
}

/// Stop the background automation scheduler cleanly on app shutdown.
pub fn shutdown() {
    if let Some(svc) = GLOBAL.get() {
        svc.app_shutting_down.store(true, Ordering::Release);
        svc.enabled.store(false, Ordering::Release);
        svc.shutdown_flag.store(true, Ordering::Release);
        {
            let (lock, cvar) = &*svc.shutdown_wake;
            let _guard = lock.lock_or_recover();
            cvar.notify_all();
        }
        if let Some(handle) = svc.scheduler.lock_or_recover().take() {
            handle.stop();
        }
    }
}

/// Access the global [`BotsService`] if initialized.
pub fn service() -> Option<&'static Arc<BotsService>> {
    GLOBAL.get()
}
