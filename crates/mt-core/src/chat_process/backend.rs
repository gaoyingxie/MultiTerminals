//! Default zero-overhead `ChatBackend` implementation over the existing
//! in-process `chat_process` registry.

use super::{
    ChatEventSink, ChatProcessInfo, ChatProcessSpec, ChatProcessStatus, ChatProcessSummary,
    PromptImage,
};
use crate::agent_host::ChatBackend;

#[derive(Debug, Default, Clone, Copy)]
pub struct InProcessChatBackend;

impl ChatBackend for InProcessChatBackend {
    fn open(
        &self,
        spec: ChatProcessSpec,
        on_event: ChatEventSink,
    ) -> Result<ChatProcessInfo, String> {
        super::open(spec, on_event)
    }

    fn send(&self, tab_id: &str, line: &str) -> Result<(), String> {
        super::send(tab_id, line)
    }

    fn send_prompt(&self, tab_id: &str, agent: &str, text: &str) -> Result<(), String> {
        super::send_prompt(tab_id, agent, text)
    }

    fn send_prompt_with_images(
        &self,
        tab_id: &str,
        agent: &str,
        text: &str,
        images: &[PromptImage],
    ) -> Result<(), String> {
        super::send_prompt_with_images(tab_id, agent, text, images)
    }
    fn close(&self, tab_id: &str, reason: &str) -> Result<(), String> {
        super::close_and_wait(tab_id, reason)
    }

    fn close_if_pid(
        &self,
        tab_id: &str,
        expected_pid: Option<u32>,
        reason: &str,
    ) -> Result<(), String> {
        match expected_pid {
            Some(pid) => super::close_and_wait_if_pid(tab_id, pid, reason),
            None => super::close_and_wait(tab_id, reason),
        }
    }
    fn is_running(&self, tab_id: &str) -> bool {
        super::is_running(tab_id)
    }

    fn status(&self, tab_id: &str) -> Option<ChatProcessStatus> {
        super::status(tab_id)
    }

    fn list(&self) -> Vec<ChatProcessSummary> {
        super::list()
    }

    fn shutdown_all(&self) {
        super::shutdown_all()
    }
}
