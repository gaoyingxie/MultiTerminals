//! Host-managed orchestration worker and single-turn automation integration tests.

use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::execution_policy::SessionExecutionPolicy;
use crate::agent_host::SingleTurnRunContext;
use crate::host_spi::{ChatAgentKind, SingleTurnRequest};

use super::chaos_mock_tests::{install_mock_agent, write_mock_config};
use super::chaos_support_tests::{
    pi_spec, wait_until, TempDir, TestClient,
};
use super::protocol::{ClientRole, Request};
use super::{AgentHost, AgentHostConfig, SessionLogConfig};

fn host_config() -> AgentHostConfig {
    AgentHostConfig {
        idle_exit: Duration::from_secs(10),
        watchdog_interval: Duration::from_millis(20),
        log_config: SessionLogConfig::default(),
        enable_orchestration: true,
        install_orchestration_global: false,
    }
}

#[test]
fn host_single_turn_registers_live_automation_run_and_streams_events() {
    install_mock_agent();
    let root = TempDir::new("host-automation");
    let data = root.path().join("data");
    let work = root.path().join("work");
    write_mock_config(
        &work,
        json!({"scenario": "paced_stream", "total": 40, "chunk": 5, "pauseMs": 40}),
    );
    let host = AgentHost::start_with_config(&data, host_config()).unwrap();
    let record = super::protocol::read_discovery(&data).unwrap();
    let run_id = "run_host_live";
    let worker = thread::spawn({
        let record = record.clone();
        let work = work.clone();
        move || {
            let mut client = TestClient::connect(&record, ClientRole::Controller);
            let request = SingleTurnRequest {
                agent: ChatAgentKind::Pi,
                owner_id: "bot_live".to_string(),
                home_path: work,
                run_id: run_id.to_string(),
                run_session_id: "botrun_run_host_live".to_string(),
                execution_policy: SessionExecutionPolicy::Full,
                prompt: "say done".to_string(),
                model: None,
                provider: None,
                effort: None,
                permission: "full".to_string(),
            };
            let context = SingleTurnRunContext::from_runtime(
                vec![("MT_BOT_ID".to_string(), "bot_live".to_string())],
                Vec::new(),
                Some("host automation test".to_string()),
                crate::host_spi::SessionMcpConfig::default(),
            );
            let result = client.request(move |rid| Request::RunSingleTurn {
                rid,
                request: Box::new(request),
                context,
            });
            (result, client.turn_events)
        }
    });

    assert!(
        wait_until(Duration::from_secs(4), || {
            super::live_work(&data)
                .automation_run_ids
                .iter()
                .any(|id| id == run_id)
        }),
        "live automation run id must be visible on the host while running"
    );
    let (result, events) = worker.join().unwrap();
    let result = result.expect("host single turn should succeed");
    let reply = result["replyText"].as_str().unwrap_or_default();
    assert!(
        reply.contains("t1") && reply.contains("t40"),
        "unexpected automation reply: {reply}"
    );
    assert!(!events.is_empty(), "expected streamed turn events");
    assert!(
        wait_until(Duration::from_secs(4), || {
            !super::live_work(&data)
                .automation_run_ids
                .iter()
                .any(|id| id == run_id)
        }),
        "live automation run id must clear after completion"
    );
    host.shutdown();
    host.wait();
}

#[test]
fn host_orchestration_spawn_registers_live_worker_and_rpc_lists_it() {
    install_mock_agent();
    let root = TempDir::new("host-orch-worker");
    let data = root.path().join("data");
    let work = root.path().join("work");
    write_mock_config(
        &work,
        json!({"scenario": "paced_stream", "total": 100, "chunk": 5, "pauseMs": 40}),
    );
    let host = AgentHost::start_with_config(&data, host_config()).unwrap();
    let record = super::protocol::read_discovery(&data).unwrap();
    let mut client = TestClient::connect(&record, ClientRole::Controller);
    let endpoint = client
        .request(|rid| Request::Orch {
            rid,
            op: "http_endpoint".to_string(),
            payload: Value::Null,
        })
        .unwrap();
    let url = endpoint["url"].as_str().unwrap().to_string();
    let token = endpoint["token"].as_str().unwrap().to_string();
    client.open(pi_spec("parent-session", &work));

    let response: Value = reqwest::blocking::Client::new()
        .post(format!("{url}/v1/orch/spawn"))
        .header("Authorization", format!("Bearer {token}"))
        .header("X-MT-Session-Id", "parent-session")
        .json(&json!({"task": "inspect the repository", "agent": "pi"}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(response["ok"], true, "spawn failed: {response}");
    let worker_id = response["worker"]["id"].as_str().unwrap().to_string();

    assert!(
        wait_until(Duration::from_secs(4), || {
            super::live_work(&data)
                .worker_ids
                .iter()
                .any(|id| id == &worker_id)
        }),
        "live worker id {worker_id} must be visible on the host"
    );
    let listed = client
        .request(|rid| Request::Orch {
            rid,
            op: "list_workers".to_string(),
            payload: Value::Null,
        })
        .unwrap();
    assert!(
        listed
            .as_array()
            .is_some_and(|workers| workers.iter().any(|w| w["id"] == worker_id)),
        "orchestration RPC list_workers must return {worker_id}: {listed}"
    );
    let stopped = client
        .request(|rid| Request::Orch {
            rid,
            op: "stop_worker".to_string(),
            payload: json!({ "workerId": worker_id }),
        })
        .unwrap();
    assert_eq!(stopped["id"], worker_id);
    assert!(
        wait_until(Duration::from_secs(4), || {
            !super::live_work(&data)
                .worker_ids
                .iter()
                .any(|id| id == &worker_id)
        }),
        "stopped worker {worker_id} must clear from live worker ids"
    );
    drop(client);
    host.shutdown();
    host.wait();
}
