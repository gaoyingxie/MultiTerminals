//! Handoff delivery, session queues and usage-limit stops.
//!
//! Split out of `lib.rs`; see `service/mod.rs` for the layout.

use crate::*;


pub(crate) fn apply_answer_delivery_locked(
    inner: &mut BotsInner,
    bot_id: &str,
    item_id: &str,
    request_id: &str,
    state: AnswerDeliveryState,
    error: Option<String>,
    now: u64,
) -> bool {
    let Some(item) = inner
        .items
        .iter_mut()
        .find(|i| i.id == item_id && i.bot_id == bot_id)
    else {
        return false;
    };
    let Some(delivery) = item.answer_delivery.as_mut() else {
        return false;
    };
    if delivery.request_id != request_id {
        return false;
    }
    delivery.state = state;
    delivery.updated_at = now;
    delivery.error = error;
    true
}
impl BotsService {
    pub fn roster_for_bot(&self, self_bot_id: &str) -> Vec<BotRecord> {
        let inner = self.inner.lock_or_recover();
        inner
            .bots
            .iter()
            .filter(|b| b.id != self_bot_id)
            .cloned()
            .collect()
    }

    pub fn list_handoffs_for_bot(&self, bot_id: &str, direction: &str) -> Vec<BotHandoffRecord> {
        let inner = self.inner.lock_or_recover();
        let dir = direction.trim().to_ascii_lowercase();
        inner
            .handoffs
            .iter()
            .filter(|h| match dir.as_str() {
                "inbox" | "in" => h.to_bot_id == bot_id,
                "outbox" | "out" => h.from_bot_id == bot_id,
                _ => h.to_bot_id == bot_id || h.from_bot_id == bot_id,
            })
            .cloned()
            .collect()
    }

    pub fn create_handoff(&self, input: BotHandoffCreateInput) -> Result<BotHandoffRecord, String> {
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err("handoff title cannot be empty".to_string());
        }
        let message = input.message.trim().to_string();
        if message.is_empty() {
            return Err("handoff message cannot be empty".to_string());
        }
        let kind = input.kind.unwrap_or_default();
        let priority = input.priority.unwrap_or(BotItemPriority::Normal);
        let now = now_ms();

        let (record, target_bot_paused, target_session_id, wake_prompt) = {
            let mut inner = self.inner.lock_or_recover();
            let from_bot = inner
                .bots
                .iter()
                .find(|b| b.id == input.from_bot_id)
                .cloned()
                .ok_or_else(|| format!("sender bot not found: {}", input.from_bot_id))?;
            let to_bot = handoff::resolve_target_bot(&inner.bots, &input.to_bot)?.clone();
            if from_bot.id == to_bot.id {
                return Err("cannot hand off to the same bot".to_string());
            }

            let item_id = mt_host::mint_id("item");
            let item_status = match kind {
                BotHandoffKind::Question => BotItemStatus::NeedsYou,
                BotHandoffKind::Status => BotItemStatus::Planned,
                BotHandoffKind::Handoff => BotItemStatus::Working,
            };
            let item_question = if kind == BotHandoffKind::Question {
                Some(BotItemQuestion {
                    prompt: message.clone(),
                    options: Vec::new(),
                })
            } else {
                None
            };
            let item = BotItem {
                id: item_id.clone(),
                bot_id: to_bot.id.clone(),
                session_id: to_bot
                    .main_session_id_resolved()
                    .map(str::to_string)
                    .or_else(|| to_bot.active_session_id.clone()),
                title: title.clone(),
                description: message.clone(),
                status: item_status,
                priority,
                question: item_question,
                owner_answer: None,
                answer_delivery: None,
                artifacts: Vec::new(),
                updates: vec![BotItemUpdate {
                    id: mt_host::mint_id("upd"),
                    author: BotItemAuthor::Bot,
                    text: format!("Peer {} from {}: {}", kind_label(kind), from_bot.name, message),
                    status: Some(item_status),
                    created_at: now,
                    attachments: Vec::new(),
                }],
                created_at: now,
                updated_at: now,
                resolved_at: None,
                source_bot_id: Some(from_bot.id.clone()),
                source_bot_name: Some(from_bot.name.clone()),
                wait_kind: None,
                wait_reason: None,
                resume_at: None,
                waiting_check_back_at: None,
                links: Vec::new(),
                kind: BotItemKind::Task,
                snoozed_until: None,
                extra: serde_json::Map::new(),
            };
            inner.items.insert(0, item);

            let record = BotHandoffRecord {
                id: mt_host::mint_id("hoff"),
                from_bot_id: from_bot.id.clone(),
                from_bot_name: from_bot.name.clone(),
                to_bot_id: to_bot.id.clone(),
                to_bot_name: to_bot.name.clone(),
                kind,
                title,
                message,
                priority,
                item_id: Some(item_id),
                created_at: now,
                extra: serde_json::Map::new(),
            };
            inner.handoffs.insert(0, record.clone());
            handoff::trim_handoffs(&mut inner.handoffs, handoff::MAX_HANDOFFS_HISTORY);

            self.persist_items_locked(&inner)?;
            self.persist_handoffs_locked(&inner)?;

            let target_session_id = to_bot
                .main_session_id_resolved()
                .map(str::to_string)
                .or_else(|| to_bot.active_session_id.clone())
                .or_else(|| to_bot.sessions.last().map(|s| s.session_id.clone()))
                .unwrap_or_default();
            let wake_prompt = handoff::format_handoff_wake_prompt(&record);
            (
                record,
                to_bot.status == BotStatus::Paused,
                target_session_id,
                wake_prompt,
            )
        };

        if !target_bot_paused && !target_session_id.is_empty() {
            let delivered = self.deliver_or_queue(
                &record.to_bot_id,
                &target_session_id,
                BotDeliveryKind::Handoff,
                record.item_id.clone(),
                wake_prompt.clone(),
                false,
            );
            self.emit_wake(BotWakeEvent {
                bot_id: record.to_bot_id.clone(),
                session_id: target_session_id,
                item_id: record.item_id.clone().unwrap_or_default(),
                prompt: wake_prompt,
                delivered,
            });
        }

        self.emit_changed("handoff_created");
        Ok(record)
    }

    // ------------------------------------------------- Delivery Queue & Limits

    /// Deliver `prompt` immediately if the session is `RpcIdle`, not optimistically busy,
    /// not usage-limited, has no queued backlog, and `held_by_owner` is false.
    /// Otherwise enqueue persistently in `runtime_state.json`.
    pub fn deliver_or_queue(
        &self,
        bot_id: &str,
        session_id: &str,
        kind: BotDeliveryKind,
        item_id: Option<String>,
        prompt: String,
        held_by_owner: bool,
    ) -> bool {
        self.deliver_or_queue_attachments(
            bot_id,
            session_id,
            kind,
            item_id,
            prompt,
            Vec::new(),
            held_by_owner,
        )
    }

    pub(crate) fn apply_answer_delivery(
        &self,
        bot_id: &str,
        item_id: &str,
        request_id: &str,
        state: AnswerDeliveryState,
        error: Option<String>,
    ) -> bool {
        let now = now_ms();
        let mut inner = self.inner.lock_or_recover();
        let changed =
            apply_answer_delivery_locked(&mut inner, bot_id, item_id, request_id, state, error, now);
        if changed {
            if let Err(e) = self.persist_items_locked(&inner) {
                log("bots", "failed to persist answer delivery state", Some(&e));
            }
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub fn deliver_or_queue_attachments(
        &self,
        bot_id: &str,
        session_id: &str,
        kind: BotDeliveryKind,
        item_id: Option<String>,
        prompt: String,
        attachments: Vec<BotItemAttachment>,
        held_by_owner: bool,
    ) -> bool {
        self.deliver_or_queue_with_attachments(
            bot_id,
            session_id,
            kind,
            item_id,
            prompt,
            attachments,
            held_by_owner,
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn deliver_or_queue_with<P, S>(
        &self,
        bot_id: &str,
        session_id: &str,
        kind: BotDeliveryKind,
        item_id: Option<String>,
        prompt: String,
        held_by_owner: bool,
        probe_state: P,
        send_fn: S,
    ) -> bool
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        self.deliver_or_queue_with_attachments(
            bot_id,
            session_id,
            kind,
            item_id,
            prompt,
            Vec::new(),
            held_by_owner,
            probe_state,
            send_fn,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn deliver_or_queue_with_attachments<P, S>(
        &self,
        bot_id: &str,
        session_id: &str,
        kind: BotDeliveryKind,
        item_id: Option<String>,
        prompt: String,
        attachments: Vec<BotItemAttachment>,
        held_by_owner: bool,
        probe_state: P,
        send_fn: S,
    ) -> bool
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        self.deliver_or_queue_with_attachments_and_request(
            bot_id,
            session_id,
            kind,
            item_id,
            None,
            prompt,
            attachments,
            held_by_owner,
            probe_state,
            send_fn,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn deliver_or_queue_with_attachments_and_request<P, S>(
        &self,
        bot_id: &str,
        session_id: &str,
        kind: BotDeliveryKind,
        item_id: Option<String>,
        request_id: Option<&str>,
        prompt: String,
        attachments: Vec<BotItemAttachment>,
        held_by_owner: bool,
        probe_state: P,
        send_fn: S,
    ) -> bool
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        if !self.is_enabled() {
            return false;
        }
        if session_id.is_empty() {
            return false;
        }
        if let (Some(iid), Some(req)) = (item_id.as_deref(), request_id) {
            let inner = self.inner.lock_or_recover();
            let already_delivered = inner.items.iter().any(|i| {
                i.bot_id == bot_id
                    && i.id == iid
                    && i.answer_delivery.as_ref().is_some_and(|d| {
                        d.request_id == req && d.state == AnswerDeliveryState::Delivered
                    })
            });
            if already_delivered {
                return true;
            }
        }
        let can_try_immediate = if held_by_owner {
            false
        } else {
            let inner = self.inner.lock_or_recover();
            !inner.usage_limits.is_limited(session_id)
                && !inner.delivery_queue.is_optimistic_busy(session_id)
                && !inner.delivery_queue.has_ready_for_session(session_id)
        };

        if can_try_immediate {
            if let mt_host::host_spi::HostSessionState::RpcIdle { tab_id, agent } =
                probe_state(session_id)
            {
                let claimed = {
                    let mut inner = self.inner.lock_or_recover();
                    if !inner.usage_limits.is_limited(session_id)
                        && !inner.delivery_queue.is_optimistic_busy(session_id)
                        && !inner.delivery_queue.has_ready_for_session(session_id)
                    {
                        inner.delivery_queue.mark_optimistic_busy(session_id);
                        true
                    } else {
                        false
                    }
                };
                if claimed {
                    let wire_prompt = format_delivery_with_attachments(&prompt, &attachments);
                    match send_fn(&tab_id, &agent, &wire_prompt) {
                        Ok(()) => {
                            if let (Some(iid), Some(req)) = (item_id.as_deref(), request_id) {
                                self.apply_answer_delivery(
                                    bot_id,
                                    iid,
                                    req,
                                    AnswerDeliveryState::Delivered,
                                    None,
                                );
                            }
                            return true;
                        }
                        Err(e) => {
                            log(
                                "bots",
                                "immediate delivery failed; queuing for retry",
                                Some(&e),
                            );
                            let now = now_ms();
                            let mut inner = self.inner.lock_or_recover();
                            inner.delivery_queue.clear_optimistic_busy(session_id);
                            inner.delivery_queue.enqueue(BotQueuedDelivery {
                                id: mt_host::mint_id("dlv"),
                                bot_id: bot_id.to_string(),
                                session_id: session_id.to_string(),
                                kind,
                                item_id: item_id.clone(),
                                request_id: request_id.map(str::to_string),
                                prompt: prompt.clone(),
                                attachments: attachments.clone(),
                                held_by_owner: false,
                                created_at: now,
                            });
                            let mut answer_changed = false;
                            if let (Some(iid), Some(req)) = (item_id.as_deref(), request_id) {
                                answer_changed = apply_answer_delivery_locked(
                                    &mut inner,
                                    bot_id,
                                    iid,
                                    req,
                                    AnswerDeliveryState::Failed,
                                    Some(e.clone()),
                                    now,
                                );
                            }
                            let _ = self.persist_runtime_state_locked(&inner);
                            if answer_changed {
                                let _ = self.persist_items_locked(&inner);
                            }
                            drop(inner);
                            self.emit_changed("delivery_queued");
                            return false;
                        }
                    }
                }
            }
        }

        let reason = if held_by_owner {
            "delivery_held"
        } else {
            "delivery_queued"
        };
        {
            let mut inner = self.inner.lock_or_recover();
            inner.delivery_queue.enqueue(BotQueuedDelivery {
                id: mt_host::mint_id("dlv"),
                bot_id: bot_id.to_string(),
                session_id: session_id.to_string(),
                kind,
                item_id,
                request_id: request_id.map(str::to_string),
                prompt,
                attachments,
                held_by_owner,
                created_at: now_ms(),
            });
            let _ = self.persist_runtime_state_locked(&inner);
        }
        self.emit_changed(reason);
        false
    }

    /// Coalesce and dispatch all ready (non-held) queued deliveries for `session_id`
    /// if the session is `RpcIdle`, not optimistically busy, and not usage-limited.
    /// Returns the number of deliveries dispatched in this turn.
    pub fn drain_session_queue(&self, session_id: &str) -> usize {
        self.drain_session_queue_with(
            session_id,
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
        )
    }

    pub(crate) fn drain_session_queue_with<P, S>(
        &self,
        session_id: &str,
        probe_state: P,
        send_fn: S,
    ) -> usize
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        if !self.is_enabled() {
            return 0;
        }
        if session_id.is_empty() {
            return 0;
        }
        {
            let inner = self.inner.lock_or_recover();
            if inner.usage_limits.is_limited(session_id)
                || inner.delivery_queue.is_optimistic_busy(session_id)
                || !inner.delivery_queue.has_ready_for_session(session_id)
            {
                return 0;
            }
        }

        let mt_host::host_spi::HostSessionState::RpcIdle { tab_id, agent } =
            probe_state(session_id)
        else {
            return 0;
        };

        let batch = {
            let mut inner = self.inner.lock_or_recover();
            if inner.usage_limits.is_limited(session_id)
                || inner.delivery_queue.is_optimistic_busy(session_id)
            {
                return 0;
            }
            let ready = inner.delivery_queue.take_ready_for_session(session_id);
            if ready.is_empty() {
                return 0;
            }
            inner.delivery_queue.mark_optimistic_busy(session_id);
            let _ = self.persist_runtime_state_locked(&inner);
            ready
        };

        let count = batch.len();
        let prompt = coalesce_deliveries(&batch);
        match send_fn(&tab_id, &agent, &prompt) {
            Ok(()) => {
                let now = now_ms();
                let mut answer_changed = false;
                {
                    let mut inner = self.inner.lock_or_recover();
                    for d in &batch {
                        if d.kind != BotDeliveryKind::ItemAnswer {
                            continue;
                        }
                        if let (Some(iid), Some(req)) =
                            (d.item_id.as_deref(), d.request_id.as_deref())
                        {
                            answer_changed |= apply_answer_delivery_locked(
                                &mut inner,
                                &d.bot_id,
                                iid,
                                req,
                                AnswerDeliveryState::Delivered,
                                None,
                                now,
                            );
                        }
                    }
                    if answer_changed {
                        let _ = self.persist_items_locked(&inner);
                    }
                }
                self.emit_changed("delivery_drained");
                count
            }
            Err(e) => {
                log(
                    "bots",
                    "failed to send coalesced delivery batch; requeuing",
                    Some(&e),
                );
                let now = now_ms();
                let mut answer_changed = false;
                {
                    let mut inner = self.inner.lock_or_recover();
                    inner.delivery_queue.clear_optimistic_busy(session_id);
                    for d in &batch {
                        if d.kind != BotDeliveryKind::ItemAnswer {
                            continue;
                        }
                        if let (Some(iid), Some(req)) =
                            (d.item_id.as_deref(), d.request_id.as_deref())
                        {
                            answer_changed |= apply_answer_delivery_locked(
                                &mut inner,
                                &d.bot_id,
                                iid,
                                req,
                                AnswerDeliveryState::Failed,
                                Some(e.clone()),
                                now,
                            );
                        }
                    }
                    inner.delivery_queue.requeue_front(batch);
                    let _ = self.persist_runtime_state_locked(&inner);
                    if answer_changed {
                        let _ = self.persist_items_locked(&inner);
                    }
                }
                self.emit_changed("delivery_requeued");
                0
            }
        }
    }

    /// Called when an RPC session finishes a turn: clears optimistic-busy and drains
    /// any coalesced ready deliveries for `session_id`.
    pub fn on_session_turn_end(&self, session_id: &str) -> usize {
        self.on_session_turn_end_with(
            session_id,
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
        )
    }

    pub(crate) fn on_session_turn_end_with<P, S>(
        &self,
        session_id: &str,
        probe_state: P,
        send_fn: S,
    ) -> usize
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        if !self.is_enabled() {
            return 0;
        }
        if session_id.is_empty() {
            return 0;
        }
        let mut armed_look_around = false;
        let mut session_aliases: Vec<String> = vec![session_id.to_string()];
        {
            let mut inner = self.inner.lock_or_recover();
            let now = now_ms();
            let mut matched_idx = None;
            for (idx, b) in inner.bots.iter().enumerate() {
                if let Some(sess) = b
                    .sessions
                    .iter()
                    .find(|s| s.id == session_id || s.session_id == session_id)
                {
                    if !session_aliases.contains(&sess.id) {
                        session_aliases.push(sess.id.clone());
                    }
                    if !session_aliases.contains(&sess.session_id) {
                        session_aliases.push(sess.session_id.clone());
                    }
                    matched_idx = Some(idx);
                    break;
                }
            }
            for alias in &session_aliases {
                inner.delivery_queue.clear_optimistic_busy(alias);
            }
            if let Some(idx) = matched_idx {
                if inner.bots[idx].look_around.armed_at.is_none() {
                    inner.bots[idx].look_around.armed_at = Some(now);
                    inner.bots[idx].updated_at = now;
                    armed_look_around = true;
                    if let Err(e) = self.persist_registry_locked(&inner) {
                        log(
                            "bots",
                            "failed to persist registry after arming look_around",
                            Some(&e),
                        );
                    }
                }
            }
        }
        if armed_look_around {
            self.emit_changed("bot_look_around_armed");
        }
        let mut drained = 0;
        for alias in session_aliases {
            drained += self.drain_session_queue_with(&alias, &probe_state, &send_fn);
        }
        drained
    }

    /// Release all owner-held answers for `bot_id` and immediately drain affected idle sessions.
    pub fn release_held_answers(&self, bot_id: &str) -> Result<usize, String> {
        self.release_held_answers_with(
            bot_id,
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
        )
    }

    pub(crate) fn release_held_answers_with<P, S>(
        &self,
        bot_id: &str,
        probe_state: P,
        send_fn: S,
    ) -> Result<usize, String>
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        let (released, sessions) = {
            let mut inner = self.inner.lock_or_recover();
            let res = inner.delivery_queue.release_held_for_bot(bot_id);
            if res.0 > 0 {
                self.persist_runtime_state_locked(&inner)?;
            }
            res
        };
        if released > 0 {
            self.emit_changed("held_answers_released");
            for sid in sessions {
                self.drain_session_queue_with(&sid, &probe_state, &send_fn);
            }
        }
        Ok(released)
    }

    /// Discard all owner-held answers for `bot_id`.
    pub fn clear_held_answers(&self, bot_id: &str) -> Result<usize, String> {
        let removed = {
            let mut inner = self.inner.lock_or_recover();
            let count = inner.delivery_queue.clear_held_for_bot(bot_id);
            if count > 0 {
                self.persist_runtime_state_locked(&inner)?;
            }
            count
        };
        if removed > 0 {
            self.emit_changed("held_answers_cleared");
        }
        Ok(removed)
    }

    /// Record a detected usage/rate limit stop for a session or worker and recompute
    /// `Waiting(UsageLimit)` states on associated items.
    pub fn record_usage_limit_stop(
        &self,
        target_id: &str,
        bot_id: Option<String>,
        detected: DetectedUsageLimit,
    ) -> UsageLimitStop {
        let workers = mt_host::host_spi::list_workers(None);
        self.record_usage_limit_stop_at(target_id, bot_id, detected, now_ms(), &workers)
    }

    pub(crate) fn record_usage_limit_stop_at(
        &self,
        target_id: &str,
        bot_id: Option<String>,
        detected: DetectedUsageLimit,
        now: u64,
        workers: &[mt_host::host_spi::HostWorkerRecord],
    ) -> UsageLimitStop {
        let stop = {
            let mut inner = self.inner.lock_or_recover();
            let resolved_bot_id =
                bot_id.or_else(|| resolve_bot_id_for_target(&inner.bots, target_id, workers));
            let stop = inner
                .usage_limits
                .record_stop(target_id, resolved_bot_id, detected, now);

            let mut items_dirty =
                recompute_items_for_limits_locked(&mut inner, workers, now);

            // If automatic resume attempts are already exhausted and the provider rejected
            // us again, escalate waiting items to `needs_you` so the owner can intervene.
            if stop.is_exhausted() {
                items_dirty |= escalate_exhausted_items_locked(&mut inner, &stop, workers, now);
            }

            let _ = self.persist_runtime_state_locked(&inner);
            if items_dirty {
                let _ = self.persist_items_locked(&inner);
            }
            stop
        };
        self.emit_changed("usage_limit_recorded");
        stop
    }

    /// Clear a usage-limit stop for `target_id`, restoring affected `Waiting(UsageLimit)`
    /// items back to `Working` and draining any deliveries held back by the limit.
    pub fn clear_usage_limit_stop(&self, target_id: &str) -> bool {
        let workers = mt_host::host_spi::list_workers(None);
        let cleared = self.clear_usage_limit_stop_at(target_id, now_ms(), &workers);
        if cleared {
            self.drain_session_queue(target_id);
        }
        cleared
    }

    pub(crate) fn clear_usage_limit_stop_at(
        &self,
        target_id: &str,
        now: u64,
        workers: &[mt_host::host_spi::HostWorkerRecord],
    ) -> bool {
        let removed = {
            let mut inner = self.inner.lock_or_recover();
            if inner.usage_limits.clear_stop(target_id).is_none() {
                return false;
            }
            let items_dirty = recompute_items_for_limits_locked(&mut inner, workers, now);
            let _ = self.persist_runtime_state_locked(&inner);
            if items_dirty {
                let _ = self.persist_items_locked(&inner);
            }
            true
        };
        if removed {
            self.emit_changed("usage_limit_cleared");
        }
        removed
    }

    /// Invoked on the 15s scheduler tick: auto-resume any usage-limited sessions/workers
    /// whose reset window (plus jitter/backoff) has elapsed and whose bot has
    /// `auto_resume_on_limit == true` and `status == Active`.
    pub(crate) fn process_due_usage_limit_resumes(&self, now: u64) {
        let workers = mt_host::host_spi::list_workers(None);
        self.process_due_usage_limit_resumes_with(
            now,
            &workers,
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
            |worker_id, msg| mt_host::host_spi::resume_worker(worker_id, Some(msg)).map(|_| ()),
        );
    }

    pub(crate) fn process_due_usage_limit_resumes_with<P, S, W>(
        &self,
        now: u64,
        workers: &[mt_host::host_spi::HostWorkerRecord],
        probe_state: P,
        send_fn: S,
        resume_worker_fn: W,
    ) where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
        W: Fn(&str, &str) -> Result<(), String>,
    {
        if self.is_shutting_down() {
            return;
        }
        const RESUME_NOTE: &str =
            "[Usage limit window reset — auto-resuming. Continue your interrupted work from where you left off.]";

        let claimed: Vec<UsageLimitStop> = {
            let mut inner = self.inner.lock_or_recover();
            let due = inner
                .usage_limits
                .due_for_resume(now, |stop| auto_resume_allowed_for_stop(&inner.bots, stop));
            let mut claimed = Vec::with_capacity(due.len());
            for stop in due {
                if let Some(started) = inner
                    .usage_limits
                    .mark_resume_started(&stop.target_id, now)
                {
                    claimed.push(started);
                }
            }
            if !claimed.is_empty() {
                let _ = self.persist_runtime_state_locked(&inner);
            }
            claimed
        };

        for stop in claimed {
            let target_id = stop.target_id.clone();
            let is_known_worker = workers.iter().any(|w| w.id == target_id);
            let dispatch_result: Result<bool, String> = if is_known_worker {
                resume_worker_fn(&target_id, RESUME_NOTE).map(|()| false)
            } else {
                match probe_state(&target_id) {
                    mt_host::host_spi::HostSessionState::RpcIdle { tab_id, agent } => {
                        let batch = {
                            let mut inner = self.inner.lock_or_recover();
                            let ready = inner.delivery_queue.take_ready_for_session(&target_id);
                            inner.delivery_queue.mark_optimistic_busy(&target_id);
                            let _ = self.persist_runtime_state_locked(&inner);
                            ready
                        };
                        let prompt = if batch.is_empty() {
                            RESUME_NOTE.to_string()
                        } else {
                            format!("{RESUME_NOTE}\n\n{}", coalesce_deliveries(&batch))
                        };
                        match send_fn(&tab_id, &agent, &prompt) {
                            Ok(()) => Ok(false),
                            Err(err) => {
                                let mut inner = self.inner.lock_or_recover();
                                inner.delivery_queue.clear_optimistic_busy(&target_id);
                                inner.delivery_queue.requeue_front(batch);
                                let _ = self.persist_runtime_state_locked(&inner);
                                Err(err)
                            }
                        }
                    }
                    mt_host::host_spi::HostSessionState::RpcBusy { .. } => {
                        // Session is already actively running again; clear the stale stop.
                        Ok(true)
                    }
                    mt_host::host_spi::HostSessionState::TerminalOrOffline => {
                        Err(format!("target session {target_id} is offline"))
                    }
                }
            };

            match dispatch_result {
                Ok(already_running) => {
                    if already_running {
                        self.clear_usage_limit_stop_at(&target_id, now, workers);
                    } else {
                        {
                            let mut inner = self.inner.lock_or_recover();
                            inner
                                .usage_limits
                                .mark_resume_dispatched(&target_id, now);
                            let _ = self.persist_runtime_state_locked(&inner);
                        }
                        self.emit_changed("usage_limit_resume_dispatched");
                    }
                }
                Err(err) => {
                    log(
                        "bots",
                        "auto-resume after usage limit failed",
                        Some(&format!("target={target_id} err={err}")),
                    );
                    let mut items_dirty = false;
                    {
                        let mut inner = self.inner.lock_or_recover();
                        if let Some(updated) =
                            inner.usage_limits.mark_resume_failed(&target_id, now)
                        {
                            if updated.is_exhausted() {
                                items_dirty = escalate_exhausted_items_locked(
                                    &mut inner,
                                    &updated,
                                    workers,
                                    now,
                                );
                            }
                        }
                        let _ = self.persist_runtime_state_locked(&inner);
                        if items_dirty {
                            let _ = self.persist_items_locked(&inner);
                        }
                    }
                    self.emit_changed("usage_limit_resume_failed");
                }
            }
        }
    }
}
