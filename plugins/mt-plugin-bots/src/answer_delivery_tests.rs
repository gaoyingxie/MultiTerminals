//! Unit tests for persisted owner-answer delivery state, retry, discard, and idempotency.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mt_host::host_spi::HostSessionState;
use mt_host::lock::LockOrRecover;

use crate::delivery_queue::BotDeliveryKind;
use crate::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
use crate::types::{
    AnswerDeliveryState, BotCreateInput, BotItem, BotItemCreateInput, BotItemQuestion,
    BotItemStatus,
};
use crate::BotsService;

struct NoopRunner;

impl AutomationRunner for NoopRunner {
    fn execute(&self, _req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        Ok(AutomationExecResult {
            reply_text: "NO_REPLY".to_string(),
            session_id: None,
            activity: Vec::new(),
            has_transcript: false,
        })
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-bots-answer-delivery-{label}-{}-{}",
        std::process::id(),
        crate::now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn idle(_session: &str) -> HostSessionState {
    HostSessionState::RpcIdle {
        tab_id: "tab-1".to_string(),
        agent: "pi".to_string(),
    }
}

fn offline(_session: &str) -> HostSessionState {
    HostSessionState::TerminalOrOffline
}

fn question_item(svc: &BotsService) -> (String, String) {
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Delivery Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            title: "Need input".to_string(),
            status: Some(BotItemStatus::NeedsYou),
            question: Some(BotItemQuestion {
                prompt: "Proceed?".to_string(),
                options: Vec::new(),
            }),
            ..Default::default()
        })
        .unwrap();
    (bot.id, item.id)
}

fn recorder() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn recording_send(
    sink: &Arc<Mutex<Vec<String>>>,
) -> impl Fn(&str, &str, &str) -> Result<(), String> {
    let sink = Arc::clone(sink);
    move |_tab, _agent, prompt| {
        sink.lock_or_recover().push(prompt.to_string());
        Ok(())
    }
}

#[test]
fn answer_item_immediate_delivery_persists_delivered() {
    let dir = temp_dir("immediate");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let (_bot_id, item_id) = question_item(&svc);
    let sent = recorder();
    let answered = svc
        .answer_item_with(
            &item_id,
            "Yes",
            false,
            Vec::new(),
            idle,
            recording_send(&sent),
        )
        .unwrap();
    assert_eq!(sent.lock_or_recover().len(), 1);
    let delivery = answered.answer_delivery.as_ref().unwrap();
    assert_eq!(delivery.state, AnswerDeliveryState::Delivered);
    assert!(delivery.error.is_none());
    assert!(!delivery.request_id.is_empty());
    assert!(svc.snapshot().queued_deliveries.is_empty());

    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let persisted = reloaded
        .snapshot()
        .items
        .into_iter()
        .find(|i| i.id == item_id)
        .unwrap()
        .answer_delivery
        .unwrap();
    assert_eq!(persisted.state, AnswerDeliveryState::Delivered);
    assert_eq!(persisted.request_id, delivery.request_id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn queued_answer_flushes_to_delivered_and_persists() {
    let dir = temp_dir("queued-flush");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let (_bot_id, item_id) = question_item(&svc);
    let queued_item = svc
        .answer_item_with(
            &item_id,
            "Yes",
            false,
            Vec::new(),
            offline,
            |_, _, _| Err("offline".to_string()),
        )
        .unwrap();
    let queued_state = queued_item.answer_delivery.as_ref().unwrap();
    assert_eq!(queued_state.state, AnswerDeliveryState::Queued);
    let queued = svc.snapshot().queued_deliveries;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].item_id.as_deref(), Some(item_id.as_str()));
    assert_eq!(
        queued[0].request_id.as_deref(),
        Some(queued_state.request_id.as_str())
    );

    let sent = recorder();
    let drained = svc.flush_delivery_queue_with(idle, recording_send(&sent));
    assert_eq!(drained, 1);
    assert_eq!(sent.lock_or_recover().len(), 1);
    assert!(svc.snapshot().queued_deliveries.is_empty());
    let delivered = svc
        .get_item(&item_id)
        .unwrap()
        .answer_delivery
        .unwrap();
    assert_eq!(delivered.state, AnswerDeliveryState::Delivered);
    assert_eq!(delivered.request_id, queued_state.request_id);

    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let persisted = reloaded.get_item(&item_id).unwrap().answer_delivery.unwrap();
    assert_eq!(persisted.state, AnswerDeliveryState::Delivered);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_answer_retry_delivers_and_clears_old_queue_entry() {
    let dir = temp_dir("failed-retry");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let (bot_id, item_id) = question_item(&svc);
    let failed = svc
        .answer_item_with(
            &item_id,
            "Yes",
            false,
            Vec::new(),
            idle,
            |_, _, _| Err("tab crashed".to_string()),
        )
        .unwrap();
    let failed_state = failed.answer_delivery.as_ref().unwrap();
    assert_eq!(failed_state.state, AnswerDeliveryState::Failed);
    assert_eq!(failed_state.error.as_deref(), Some("tab crashed"));
    assert_eq!(svc.snapshot().queued_deliveries.len(), 1);

    let sent = recorder();
    let retried = svc
        .retry_item_answer_with(&bot_id, &item_id, idle, recording_send(&sent))
        .unwrap();
    assert_eq!(sent.lock_or_recover().len(), 1);
    let delivered = retried.answer_delivery.as_ref().unwrap();
    assert_eq!(delivered.state, AnswerDeliveryState::Delivered);
    assert!(delivered.error.is_none());
    assert_eq!(delivered.request_id, failed_state.request_id);
    assert!(svc.snapshot().queued_deliveries.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn queued_flush_failure_marks_failed_then_retry_delivers() {
    let dir = temp_dir("flush-fail-retry");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let (bot_id, item_id) = question_item(&svc);
    svc.answer_item_with(
        &item_id,
        "Yes",
        false,
        Vec::new(),
        offline,
        |_, _, _| Err("offline".to_string()),
    )
    .unwrap();
    let sent = recorder();
    let drained = svc
        .flush_delivery_queue_with(idle, |_, _, _| Err("send failed".to_string()));
    assert_eq!(drained, 0);
    let failed = svc.get_item(&item_id).unwrap().answer_delivery.unwrap();
    assert_eq!(failed.state, AnswerDeliveryState::Failed);
    assert_eq!(failed.error.as_deref(), Some("send failed"));
    assert_eq!(svc.snapshot().queued_deliveries.len(), 1);

    let retried = svc
        .retry_item_answer_with(&bot_id, &item_id, idle, recording_send(&sent))
        .unwrap();
    assert_eq!(sent.lock_or_recover().len(), 1);
    assert_eq!(
        retried.answer_delivery.unwrap().state,
        AnswerDeliveryState::Delivered
    );
    assert!(svc.snapshot().queued_deliveries.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discard_clears_queue_entry_and_answer_delivery() {
    let dir = temp_dir("discard");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let (bot_id, item_id) = question_item(&svc);
    svc.answer_item_with(
        &item_id,
        "Yes",
        false,
        Vec::new(),
        offline,
        |_, _, _| Err("offline".to_string()),
    )
    .unwrap();
    assert_eq!(svc.snapshot().queued_deliveries.len(), 1);

    let discarded = svc.discard_item_answer(&bot_id, &item_id).unwrap();
    assert!(discarded.answer_delivery.is_none());
    assert!(svc.snapshot().queued_deliveries.is_empty());

    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    assert!(reloaded
        .get_item(&item_id)
        .unwrap()
        .answer_delivery
        .is_none());
    assert!(reloaded.snapshot().queued_deliveries.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn same_request_id_does_not_redeliver_when_already_delivered() {
    let dir = temp_dir("idempotent");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let (bot_id, item_id) = question_item(&svc);
    let sent = recorder();
    let answered = svc
        .answer_item_with(
            &item_id,
            "Yes",
            false,
            Vec::new(),
            idle,
            recording_send(&sent),
        )
        .unwrap();
    assert_eq!(sent.lock_or_recover().len(), 1);
    let request_id = answered.answer_delivery.unwrap().request_id;
    let session_id = svc.get_bot(&bot_id).unwrap().sessions[0].session_id.clone();

    let retried = svc
        .retry_item_answer_with(&bot_id, &item_id, idle, recording_send(&sent))
        .unwrap();
    assert_eq!(
        retried.answer_delivery.unwrap().state,
        AnswerDeliveryState::Delivered
    );
    let redelivered = svc.deliver_or_queue_with_attachments_and_request(
        &bot_id,
        &session_id,
        BotDeliveryKind::ItemAnswer,
        Some(item_id.clone()),
        Some(request_id.as_str()),
        "duplicate".to_string(),
        Vec::new(),
        false,
        idle,
        recording_send(&sent),
    );
    assert!(redelivered);
    assert_eq!(sent.lock_or_recover().len(), 1);
    assert!(svc.snapshot().queued_deliveries.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_item_json_without_answer_delivery_deserializes() {
    let legacy = serde_json::json!({
        "id": "item_legacy",
        "botId": "bot_legacy",
        "title": "Legacy item",
        "status": "needs_you",
        "priority": "normal",
        "ownerAnswer": "Yes",
        "createdAt": 1,
        "updatedAt": 2
    });
    let item: BotItem = serde_json::from_value(legacy).unwrap();
    assert!(item.answer_delivery.is_none());
    assert_eq!(item.owner_answer.as_deref(), Some("Yes"));
    let encoded = serde_json::to_value(&item).unwrap();
    assert!(encoded.get("answerDelivery").is_none());
}
