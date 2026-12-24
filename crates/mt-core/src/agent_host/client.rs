//! NDJSON client: low-level `AgentHostClient` RPCs and `RemoteChatBackend`
//! (boot-mutex connect/spawn, event streaming, reconnect with `after_seq`, idempotent sends).

use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::chat_process::{
    ChatEventSink, ChatProcessInfo, ChatProcessSpec, ChatProcessStatus, ChatProcessSummary,
    PromptImage,
};
use super::remote_events::{parse_attach_info, parse_host_snapshot, session_sub_from_result};
use super::protocol::{
    self, ClientRole, DiscoveryRecord, HelloRequest, Request, Response, PROTOCOL_VERSION,
};
use super::remote_types::RemoteShared;
use super::{HostSnapshot, HotAttachInfo};
use crate::lock::LockOrRecover;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub struct AgentHostClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    ready: Response,
}

impl AgentHostClient {
    pub fn connect(
        record: &DiscoveryRecord,
        client_id: &str,
        role: ClientRole,
    ) -> Result<Self, String> {
        let addr: SocketAddr = record
            .addr
            .parse()
            .map_err(|e| format!("invalid agent host address '{}': {e}", record.addr))?;
        Self::connect_addr(addr, &record.token, client_id, role)
    }

    pub fn connect_addr(
        addr: SocketAddr,
        token: &str,
        client_id: &str,
        role: ClientRole,
    ) -> Result<Self, String> {
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|e| format!("could not connect to agent host {addr}: {e}"))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(CONNECT_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CONNECT_TIMEOUT));
        let read_half = stream
            .try_clone()
            .map_err(|e| format!("could not clone agent host socket: {e}"))?;
        let mut reader = BufReader::new(read_half);
        let hello = Request::Hello(HelloRequest {
            protocol: PROTOCOL_VERSION,
            token: token.to_string(),
            client_id: client_id.to_string(),
            role,
        });
        protocol::write_json_line(&mut stream, &hello)?;
        let line = protocol::read_line_bounded(&mut reader, protocol::MAX_LINE_BYTES)?
            .ok_or_else(|| "agent host closed the connection during handshake".to_string())?;
        let ready: Response = serde_json::from_str(&line)
            .map_err(|e| format!("invalid agent host hello reply: {e}"))?;
        match &ready {
            Response::Ready { protocol: version, .. } if *version == PROTOCOL_VERSION => {}
            Response::Ready { protocol: version, .. } => {
                return Err(format!("agent host speaks incompatible protocol {version}"));
            }
            _ => return Err("agent host did not answer the hello with ready".to_string()),
        }
        Ok(Self { stream, reader, ready })
    }

    pub fn ready(&self) -> &Response {
        &self.ready
    }

    pub fn request(&mut self, request: Request) -> Result<Response, String> {
        let rid = request
            .rid()
            .ok_or_else(|| "hello is not a request".to_string())?;
        protocol::write_json_line(&mut self.stream, &request)?;
        let line = protocol::read_line_bounded(&mut self.reader, protocol::MAX_LINE_BYTES)?
            .ok_or_else(|| "agent host closed the connection".to_string())?;
        let response: Response = serde_json::from_str(&line)
            .map_err(|e| format!("invalid agent host reply: {e}"))?;
        match &response {
            Response::Reply { rid: got, .. } if *got == rid => Ok(response),
            Response::Reply { rid: got, .. } => {
                Err(format!("agent host reply rid {got} does not match {rid}"))
            }
            _ => Err("unexpected agent host response type".to_string()),
        }
    }

    pub fn ping(&mut self, rid: u64) -> Result<Response, String> {
        self.request(Request::Ping { rid })
    }

    pub fn stats(&mut self, rid: u64) -> Result<Response, String> {
        self.request(Request::Stats { rid })
    }

    pub fn shutdown_if_idle(&mut self, rid: u64) -> Result<Response, String> {
        self.request(Request::ShutdownIfIdle { rid })
    }
}

pub struct RemoteChatBackend {
    shared: Arc<RemoteShared>,
}

impl RemoteChatBackend {
    pub fn new(data_dir: PathBuf) -> Self {
        let client_id = format!("ui-{}", std::process::id());
        Self {
            shared: RemoteShared::new(data_dir, client_id),
        }
    }

    pub fn attach(
        &self,
        tab_id: &str,
        after_seq: u64,
        on_event: ChatEventSink,
    ) -> Result<Value, String> {
        self.shared.ensure_subscription(tab_id, after_seq, on_event);
        let tab = tab_id.to_string();
        let result = self.shared.call(move |rid| Request::AttachSession {
            rid,
            tab_id: tab.clone(),
            after_seq,
        })?;
        self.shared.apply_attach_reply(tab_id, &result);
        Ok(result)
    }

    pub fn host_snapshot(&self) -> Result<HostSnapshot, String> {
        let value = self.shared.call(|rid| Request::ListSessions { rid })?;
        Ok(parse_host_snapshot(&value))
    }

    pub fn attach_hot(
        &self,
        tab_id: &str,
        after_seq: u64,
        on_event: ChatEventSink,
    ) -> Result<HotAttachInfo, String> {
        let value = self.attach(tab_id, after_seq, on_event)?;
        Ok(parse_attach_info(&value))
    }

    pub fn session_last_seq(&self, tab_id: &str) -> Option<u64> {
        self.shared
            .state
            .lock_or_recover()
            .sessions
            .get(tab_id)
            .map(|sub| sub.last_seq)
    }

    pub fn host_epoch(&self) -> u64 {
        self.shared.host_epoch.load(Ordering::SeqCst)
    }

    pub fn session_instance_id(&self, tab_id: &str) -> Option<String> {
        self.shared
            .state
            .lock_or_recover()
            .sessions
            .get(tab_id)
            .and_then(|sub| sub.instance_id.clone())
    }

    pub fn disconnect(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        if let Some(conn) = self.shared.alive_conn() {
            conn.kill();
        }
    }
    #[cfg(test)]
    pub fn force_disconnect_for_test(&self) {
        if let Some(conn) = self.shared.alive_conn() {
            conn.kill();
            self.shared.handle_disconnect(conn.gen);
        }
    }
}

impl Drop for RemoteChatBackend {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl super::ChatBackend for RemoteChatBackend {
    fn open(
        &self,
        spec: ChatProcessSpec,
        on_event: ChatEventSink,
    ) -> Result<ChatProcessInfo, String> {
        let tab_id = spec.tab_id.clone();
        let envelope = crate::chat_process::resolve_launch_envelope(spec);
        let result = self.shared.call(move |rid| Request::OpenSession {
            rid,
            envelope: Box::new(envelope.clone()),
        })?;
        let sub = session_sub_from_result(on_event, &result);
        self.shared
            .state
            .lock_or_recover()
            .sessions
            .insert(tab_id.clone(), sub);
        let attach_tab = tab_id.clone();
        let attached = self.shared.call(move |rid| Request::AttachSession {
            rid,
            tab_id: attach_tab.clone(),
            after_seq: 0,
        })?;
        self.shared.apply_attach_reply(&tab_id, &attached);
        Ok(ChatProcessInfo {
            tab_id,
            reused: result["reused"].as_bool().unwrap_or(false),
            pid: result["pid"].as_u64().unwrap_or(0) as u32,
            developer_instructions: result["developerInstructions"].as_str().map(str::to_string),
            thread_id: result["threadId"].as_str().map(str::to_string),
        })
    }

    fn send(&self, tab_id: &str, line: &str) -> Result<(), String> {
        if !self.shared.has_session(tab_id) {
            return Err("This tab has no chat process".into());
        }
        let op_id = self.shared.next_op_id();
        let tab = tab_id.to_string();
        let line = line.to_string();
        self.shared
            .call(move |rid| Request::SendLine {
                rid,
                tab_id: tab.clone(),
                line: line.clone(),
                client_op_id: Some(op_id.clone()),
            })
            .map(|_| ())
    }

    fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
        if !self.shared.has_session(tab_id) {
            return Err("This tab has no chat process".into());
        }
        let op_id = self.shared.next_op_id();
        let tab = tab_id.to_string();
        let agent = agent.to_string();
        let text = text.to_string();
        self.shared
            .call(move |rid| Request::SendPrompt {
                rid,
                tab_id: tab.clone(),
                agent: agent.clone(),
                text: text.clone(),
                client_op_id: Some(op_id.clone()),
            })
            .map(|_| ())
    }
    fn send_prompt_with_images(
        &self,
        tab_id: &str,
        agent: &str,
        text: &str,
        images: &[PromptImage],
    ) -> Result<(), String> {
        if images.is_empty() {
            return self.send_prompt(tab_id, agent, text);
        }
        if !self.shared.has_session(tab_id) {
            return Err("This tab has no chat process".into());
        }
        let op_id = self.shared.next_op_id();
        let (tab, agent, text) = (tab_id.to_string(), agent.to_string(), text.to_string());
        let images = images.to_vec();
        self.shared
            .call(move |rid| Request::SendPromptImages {
                rid,
                tab_id: tab.clone(),
                agent: agent.clone(),
                text: text.clone(),
                images: images.clone(),
                client_op_id: Some(op_id.clone()),
            })
            .map(|_| ())
    }
    fn close(&self, tab_id: &str, reason: &str) -> Result<(), String> {
        let existed = self
            .shared
            .state
            .lock_or_recover()
            .sessions
            .remove(tab_id)
            .is_some();
        let connected = self.shared.alive_conn().is_some();
        if !existed && !connected {
            return Ok(());
        }
        let tab = tab_id.to_string();
        let reason = reason.to_string();
        let _ = self.shared.call(move |rid| Request::CloseSession {
            rid,
            tab_id: tab.clone(),
            reason: reason.clone(),
        });
        Ok(())
    }

    fn close_if_pid(
        &self,
        tab_id: &str,
        _expected_pid: Option<u32>,
        reason: &str,
    ) -> Result<(), String> {
        self.close(tab_id, reason)
    }

    fn is_remote(&self) -> bool {
        true
    }

    fn host_snapshot(&self) -> Result<HostSnapshot, String> {
        RemoteChatBackend::host_snapshot(self)
    }

    fn attach_hot(
        &self,
        tab_id: &str,
        after_seq: u64,
        on_event: ChatEventSink,
    ) -> Result<HotAttachInfo, String> {
        RemoteChatBackend::attach_hot(self, tab_id, after_seq, on_event)
    }

    fn session_last_seq(&self, tab_id: &str) -> Option<u64> {
        RemoteChatBackend::session_last_seq(self, tab_id)
    }
    fn host_epoch(&self) -> u64 {
        RemoteChatBackend::host_epoch(self)
    }

    fn session_instance_id(&self, tab_id: &str) -> Option<String> {
        RemoteChatBackend::session_instance_id(self, tab_id)
    }

    fn disconnect(&self) {
        RemoteChatBackend::disconnect(self);
    }
    fn is_running(&self, tab_id: &str) -> bool {
        self.shared
            .state
            .lock_or_recover()
            .sessions
            .get(tab_id)
            .is_some_and(|sub| sub.running)
    }

    fn status(&self, tab_id: &str) -> Option<ChatProcessStatus> {
        let state = self.shared.state.lock_or_recover();
        let sub = state.sessions.get(tab_id)?;
        Some(ChatProcessStatus {
            running: sub.running,
            pid: sub.pid,
            code: sub.code,
            stderr: sub.stderr.clone(),
            model: sub.model.clone(),
            permission: sub.permission.clone(),
        })
    }

    fn list(&self) -> Vec<ChatProcessSummary> {
        let state = self.shared.state.lock_or_recover();
        state
            .sessions
            .iter()
            .map(|(tab_id, sub)| ChatProcessSummary {
                tab_id: tab_id.clone(),
                status: ChatProcessStatus {
                    running: sub.running,
                    pid: sub.pid,
                    code: sub.code,
                    stderr: sub.stderr.clone(),
                    model: sub.model.clone(),
                    permission: sub.permission.clone(),
                },
            })
            .collect()
    }

    fn shutdown_all(&self) {
        if super::protocol::discovery_path(&self.shared.data_dir).exists() {
            let _ = self.shared.call(|rid| Request::Orch {
                rid,
                op: "shutdown_orchestration".to_string(),
                payload: Value::Null,
            });
        }
        let mut tabs: Vec<String> = self
            .shared
            .state
            .lock_or_recover()
            .sessions
            .keys()
            .cloned()
            .collect();
        let host_may_exist = !tabs.is_empty()
            || super::protocol::discovery_path(&self.shared.data_dir).exists();
        if host_may_exist {
            if let Ok(value) = self.shared.call(|rid| Request::ListSessions { rid }) {
                if let Some(sessions) = value["sessions"].as_array() {
                    for session in sessions {
                        if let Some(tab_id) = session["tabId"].as_str() {
                            if !tabs.iter().any(|known| known == tab_id) {
                                tabs.push(tab_id.to_string());
                            }
                        }
                    }
                }
            }
        }
        for tab_id in tabs {
            let _ = super::ChatBackend::close(self, &tab_id, "shutdown");
        }
        RemoteChatBackend::disconnect(self);
    }
}

