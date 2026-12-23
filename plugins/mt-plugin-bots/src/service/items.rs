//! Items, their answers and their links.
//!
//! Split out of `lib.rs`; see `service/mod.rs` for the layout.

use mt_host::log::log;

use crate::*;
use super::core::resolve_delivery_session;

fn answer_wake_prompt(item: &BotItem, answer: &str) -> String {
    match item.question.as_ref() {
        Some(q) => format!(
            "[Owner answered your question on item \"{}\" (id: {})]\nQuestion: {}\nOwner answer: {answer}\n\nContinue working on this item and update its status when finished.",
            item.title, item.id, q.prompt
        ),
        None => format!(
            "[Owner replied on item \"{}\" (id: {})]\nOwner answer: {answer}\n\nContinue working on this item and update its status when finished.",
            item.title, item.id
        ),
    }
}

impl BotsService {
    pub fn create_item(&self, input: BotItemCreateInput) -> Result<BotItem, String> {
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err("item title cannot be empty".to_string());
        }
        let attachments = match input.attachments.as_deref() {
            Some(list) if !list.is_empty() => resolve_item_attachments(list)?,
            _ => Vec::new(),
        };

        let now = now_ms();
        let item = {
            let mut inner = self.inner.lock_or_recover();
            if !inner.bots.iter().any(|b| b.id == input.bot_id) {
                return Err(format!("bot not found: {}", input.bot_id));
            }

            let status = input.status.unwrap_or_else(|| {
                if input.question.is_some() {
                    BotItemStatus::NeedsYou
                } else {
                    BotItemStatus::Planned
                }
            });
            let priority = input.priority.unwrap_or(BotItemPriority::Normal);
            let resolved_at = if status.is_terminal() { Some(now) } else { None };

            let mut updates = Vec::new();
            if let Some(ref q) = input.question {
                updates.push(BotItemUpdate {
                    id: mt_host::mint_id("upd"),
                    author: BotItemAuthor::Bot,
                    text: q.prompt.clone(),
                    status: Some(status),
                    created_at: now,
                    attachments,
                });
            } else if !attachments.is_empty() {
                updates.push(BotItemUpdate {
                    id: mt_host::mint_id("upd"),
                    author: BotItemAuthor::Bot,
                    text: String::new(),
                    status: Some(status),
                    created_at: now,
                    attachments,
                });
            }

            let item = BotItem {
                id: mt_host::mint_id("item"),
                bot_id: input.bot_id,
                session_id: clean_opt(input.session_id),
                title,
                description: input.description.unwrap_or_default(),
                status,
                priority,
                question: input.question,
                owner_answer: None,
                answer_delivery: None,
                artifacts: input.artifacts.unwrap_or_default(),
                updates,
                created_at: now,
                updated_at: now,
                resolved_at,
                source_bot_id: None,
                source_bot_name: None,
                wait_kind: None,
                wait_reason: None,
                resume_at: None,
                links: Vec::new(),
                kind: input.kind.unwrap_or_default(),
                snoozed_until: None,
                waiting_check_back_at: None,
                extra: serde_json::Map::new(),
            };

            inner.items.insert(0, item.clone());
            self.persist_items_locked(&inner)?;
            item
        };

        self.emit_changed("item_created");
        Ok(item)
    }

    pub fn update_item(&self, input: BotItemUpdateInput) -> Result<BotItem, String> {
        let attachments = match input.attachments.as_deref() {
            Some(list) if !list.is_empty() => resolve_item_attachments(list)?,
            _ => Vec::new(),
        };
        let now = now_ms();
        let updated = {
            let mut inner = self.inner.lock_or_recover();
            let item = inner
                .items
                .iter_mut()
                .find(|i| i.id == input.id)
                .ok_or_else(|| format!("item not found: {}", input.id))?;

            item.waiting_check_back_at = None;
            if let Some(title) = input.title {
                let trimmed = title.trim();
                if trimmed.is_empty() {
                    return Err("item title cannot be empty".to_string());
                }
                item.title = trimmed.to_string();
            }
            if let Some(desc) = input.description {
                item.description = desc;
            }
            if let Some(priority) = input.priority {
                item.priority = priority;
            }
            let status_changed = input.status;
            // Closing also retires an already queued wake: delivering it after the
            // owner settled the work would re-open it.
            let closed_item_id = input
                .status
                .filter(|status| status.is_terminal())
                .map(|_| item.id.clone());
            if let Some(status) = input.status {
                item.status = status;
                if status.is_terminal() {
                    item.resolved_at.get_or_insert(now);
                    item.snoozed_until = None;
                } else {
                    item.resolved_at = None;
                }
                if status == BotItemStatus::Waiting {
                    item.wait_kind = Some(BotItemWaitKind::Manual);
                    item.resume_at = None;
                } else {
                    item.wait_kind = None;
                    item.wait_reason = None;
                    item.resume_at = None;
                }
            }
            if let Some(question) = input.question {
                item.question = question;
            }
            if let Some(artifact) = input.artifact {
                let trimmed = artifact.trim();
                if !trimmed.is_empty() && !item.artifacts.iter().any(|a| a == trimmed) {
                    item.artifacts.push(trimmed.to_string());
                }
            }
            let note_text = input
                .note
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if !note_text.is_empty() || !attachments.is_empty() {
                item.updates.push(BotItemUpdate {
                    id: mt_host::mint_id("upd"),
                    author: input.author.unwrap_or(BotItemAuthor::Bot),
                    text: note_text,
                    status: status_changed,
                    created_at: now,
                    attachments,
                });
            }
            item.updated_at = now;

            let cloned = item.clone();
            self.persist_items_locked(&inner)?;
            if let Some(closed_item_id) = closed_item_id {
                if inner.delivery_queue.remove_for_item(&closed_item_id) > 0 {
                    let _ = self.persist_runtime_state_locked(&inner);
                }
            }
            cloned
        };

        self.emit_changed("item_updated");
        Ok(updated)
    }

    pub fn snooze_item(
        &self,
        item_id: &str,
        until_iso: Option<String>,
    ) -> Result<BotItem, String> {
        let now = now_ms();
        let normalized_until = match until_iso {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err("snooze timestamp cannot be empty".to_string());
                }
                let ms = parse_snooze_until_ms(trimmed).ok_or_else(|| {
                    format!("invalid snooze timestamp '{raw}': expected ISO-8601 UTC timestamp")
                })?;
                if ms <= now {
                    return Err("snooze timestamp must be in the future".to_string());
                }
                Some(format_utc_iso_ms(ms))
            }
        };

        let updated = {
            let mut inner = self.inner.lock_or_recover();
            let item = inner
                .items
                .iter_mut()
                .find(|i| i.id == item_id)
                .ok_or_else(|| format!("item not found: {item_id}"))?;

            if normalized_until.is_some() && item.status.is_terminal() {
                return Err("cannot snooze a closed item".to_string());
            }

            item.snoozed_until = normalized_until;
            item.updated_at = now;

            let cloned = item.clone();
            self.persist_items_locked(&inner)?;
            cloned
        };

        self.emit_changed("item_updated");
        Ok(updated)
    }

    pub fn sweep_expired_snoozes(&self, now_ms: u64) -> usize {
        let cleared = {
            let mut inner = self.inner.lock_or_recover();
            let count = sweep_expired_snoozes_locked(&mut inner.items, now_ms);
            if count > 0 {
                let _ = self.persist_items_locked(&inner);
            }
            count
        };
        if cleared > 0 {
            self.emit_changed("item_updated");
        }
        cleared
    }

    /// Deliver at most one 3-day Waiting check-back per bot (15-minute throttle)
    /// for Manual waits not covered by an enabled automation. Persists the
    /// `waiting_check_back_at` marker and an audit update atomically before wake.
    pub fn sweep_waiting_check_backs(&self, now: u64) -> usize {
        if !self.is_enabled() {
            return 0;
        }
        let mut deliveries: Vec<(String, String, String, String)> = Vec::new();
        {
            let mut inner = self.inner.lock_or_recover();
            let BotsInner { items, bots, automations, runs, waiting_check_back_last_by_bot, .. } = &mut *inner;
            for item in items.iter() {
                if let Some(ts) = item.waiting_check_back_at {
                    waiting_check_back_last_by_bot
                        .entry(item.bot_id.clone())
                        .and_modify(|prev| *prev = (*prev).max(ts))
                        .or_insert(ts);
                }
            }
            for item in items.iter_mut() {
                if item.status != BotItemStatus::Waiting
                    || matches!(item.wait_kind, Some(BotItemWaitKind::UsageLimit))
                    || item.waiting_check_back_at.is_some()
                    || now.saturating_sub(item.updated_at) < WAITING_CHECK_BACK_AFTER_MS
                {
                    continue;
                }
                if item_linked_to_enabled_automation(item, automations, runs) {
                    continue;
                }
                let Some(bot) = bots.iter().find(|b| b.id == item.bot_id) else { continue };
                if bot.status == BotStatus::Paused {
                    continue;
                }
                if waiting_check_back_last_by_bot
                    .get(&item.bot_id)
                    .is_some_and(|&last| now.saturating_sub(last) < WAITING_CHECK_BACK_THROTTLE_MS)
                {
                    continue;
                }
                let session_id = resolve_delivery_session(bot, item.session_id.as_deref().unwrap_or_default());
                if session_id.is_empty() {
                    continue;
                }
                let prompt = waiting_check_back_prompt(item);
                item.waiting_check_back_at = Some(now);
                item.updated_at = now;
                item.updates.push(BotItemUpdate {
                    id: mt_host::mint_id("upd"),
                    author: BotItemAuthor::System,
                    text: "3-day waiting check-back sent; re-check the waiting condition, advance the item, or escalate to needs_you.".into(),
                    status: None,
                    created_at: now,
                    attachments: Vec::new(),
                });
                waiting_check_back_last_by_bot.insert(item.bot_id.clone(), now);
                deliveries.push((item.bot_id.clone(), session_id, item.id.clone(), prompt));
            }
            if !deliveries.is_empty() {
                if let Err(e) = self.persist_items_locked(&inner) {
                    log("bots", "failed to persist items after waiting check-back", Some(&e));
                }
            }
        }
        if deliveries.is_empty() {
            return 0;
        }
        self.emit_changed("item_updated");
        for (bot_id, session_id, item_id, prompt) in &deliveries {
            let delivered = self.deliver_or_queue(
                bot_id, session_id, BotDeliveryKind::Recovery, Some(item_id.clone()), prompt.clone(), false,
            );
            self.emit_wake(BotWakeEvent {
                bot_id: bot_id.clone(), session_id: session_id.clone(), item_id: item_id.clone(),
                prompt: prompt.clone(), delivered,
            });
        }
        deliveries.len()
    }

    pub fn answer_item(
        &self,
        item_id: &str,
        answer: &str,
        hold: bool,
        attachments: Vec<BotItemAttachmentInput>,
    ) -> Result<BotItem, String> {
        self.answer_item_with(
            item_id,
            answer,
            hold,
            attachments,
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer_item_with<P, S>(
        &self,
        item_id: &str,
        answer: &str,
        hold: bool,
        attachments: Vec<BotItemAttachmentInput>,
        probe_state: P,
        send_fn: S,
    ) -> Result<BotItem, String>
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        let trimmed = answer.trim();
        if trimmed.is_empty() {
            return Err("answer cannot be empty".to_string());
        }
        let resolved_attachments = if attachments.is_empty() {
            Vec::new()
        } else {
            resolve_item_attachments(&attachments)?
        };

        let now = now_ms();
        let request_id = mt_host::mint_id("ansdlv");
        let (item, target_session_id, wake_prompt) = {
            let mut inner = self.inner.lock_or_recover();
            let item_idx = inner
                .items
                .iter()
                .position(|i| i.id == item_id)
                .ok_or_else(|| format!("item not found: {item_id}"))?;

            let bot_id = inner.items[item_idx].bot_id.clone();
            let stored_session_id = inner.items[item_idx]
                .session_id
                .clone()
                .unwrap_or_default();
            let target_session_id = inner
                .bots
                .iter()
                .find(|b| b.id == bot_id)
                .map(|b| resolve_delivery_session(b, &stored_session_id))
                .unwrap_or_default();

            let item = &mut inner.items[item_idx];
            item.owner_answer = Some(trimmed.to_string());
            item.answer_delivery = Some(AnswerDeliveryStatus {
                request_id: request_id.clone(),
                state: AnswerDeliveryState::Queued,
                updated_at: now,
                error: None,
            });
            item.status = BotItemStatus::Working;
            item.wait_kind = None;
            item.wait_reason = None;
            item.resume_at = None;
            item.waiting_check_back_at = None;
            item.resolved_at = None;
            item.snoozed_until = None;
            item.updated_at = now;
            item.updates.push(BotItemUpdate {
                id: mt_host::mint_id("upd"),
                author: BotItemAuthor::Owner,
                text: trimmed.to_string(),
                status: Some(BotItemStatus::Working),
                created_at: now,
                attachments: resolved_attachments.clone(),
            });
            let wake_prompt = answer_wake_prompt(item, trimmed);
            let cloned = item.clone();
            self.persist_items_locked(&inner)?;
            (cloned, target_session_id, wake_prompt)
        };

        let delivered = if !target_session_id.is_empty() {
            self.deliver_or_queue_with_attachments_and_request(
                &item.bot_id,
                &target_session_id,
                BotDeliveryKind::ItemAnswer,
                Some(item.id.clone()),
                Some(request_id.as_str()),
                wake_prompt.clone(),
                resolved_attachments.clone(),
                hold,
                probe_state,
                send_fn,
            )
        } else {
            false
        };

        self.emit_changed("item_answered");
        let wake_event_prompt = format_delivery_with_attachments(&wake_prompt, &resolved_attachments);
        self.emit_wake(BotWakeEvent {
            bot_id: item.bot_id.clone(),
            session_id: target_session_id,
            item_id: item.id.clone(),
            prompt: wake_event_prompt,
            delivered,
        });

        Ok(self.get_item(&item.id).unwrap_or(item))
    }

    pub fn retry_item_answer(&self, bot_id: &str, item_id: &str) -> Result<BotItem, String> {
        self.retry_item_answer_with(
            bot_id,
            item_id,
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
        )
    }

    pub(crate) fn retry_item_answer_with<P, S>(
        &self,
        bot_id: &str,
        item_id: &str,
        probe_state: P,
        send_fn: S,
    ) -> Result<BotItem, String>
    where
        P: Fn(&str) -> mt_host::host_spi::HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        let now = now_ms();
        let (item, target_session_id, wake_prompt, request_id, attachments) = {
            let mut inner = self.inner.lock_or_recover();
            let item_idx = inner
                .items
                .iter()
                .position(|i| i.id == item_id)
                .ok_or_else(|| format!("item not found: {item_id}"))?;
            if inner.items[item_idx].bot_id != bot_id {
                return Err(format!("item {item_id} does not belong to bot {bot_id}"));
            }
            if inner.items[item_idx]
                .answer_delivery
                .as_ref()
                .is_some_and(|d| d.state == AnswerDeliveryState::Delivered)
            {
                return Ok(inner.items[item_idx].clone());
            }
            let answer = inner.items[item_idx]
                .owner_answer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("item {item_id} has no owner answer to retry"))?
                .to_string();
            let request_id = inner.items[item_idx]
                .answer_delivery
                .as_ref()
                .map(|d| d.request_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| mt_host::mint_id("ansdlv"));
            let stored_session_id = inner.items[item_idx]
                .session_id
                .clone()
                .unwrap_or_default();
            let target_session_id = inner
                .bots
                .iter()
                .find(|b| b.id == bot_id)
                .map(|b| resolve_delivery_session(b, &stored_session_id))
                .unwrap_or_default();
            let removed = inner.delivery_queue.remove_for_item_bot(bot_id, item_id);
            let item = &mut inner.items[item_idx];
            let attachments = item
                .updates
                .iter()
                .rev()
                .find(|u| u.author == BotItemAuthor::Owner && u.text.trim() == answer)
                .map(|u| u.attachments.clone())
                .unwrap_or_default();
            item.answer_delivery = Some(AnswerDeliveryStatus {
                request_id: request_id.clone(),
                state: AnswerDeliveryState::Queued,
                updated_at: now,
                error: None,
            });
            item.updated_at = now;
            let wake_prompt = answer_wake_prompt(item, &answer);
            let cloned = item.clone();
            self.persist_items_locked(&inner)?;
            if removed > 0 {
                self.persist_runtime_state_locked(&inner)?;
            }
            (cloned, target_session_id, wake_prompt, request_id, attachments)
        };

        let delivered = if !target_session_id.is_empty() {
            self.deliver_or_queue_with_attachments_and_request(
                bot_id,
                &target_session_id,
                BotDeliveryKind::ItemAnswer,
                Some(item_id.to_string()),
                Some(request_id.as_str()),
                wake_prompt.clone(),
                attachments.clone(),
                false,
                probe_state,
                send_fn,
            )
        } else {
            false
        };

        self.emit_changed("item_answer_retried");
        self.emit_wake(BotWakeEvent {
            bot_id: bot_id.to_string(),
            session_id: target_session_id,
            item_id: item_id.to_string(),
            prompt: format_delivery_with_attachments(&wake_prompt, &attachments),
            delivered,
        });

        Ok(self.get_item(item_id).unwrap_or(item))
    }

    pub fn discard_item_answer(&self, bot_id: &str, item_id: &str) -> Result<BotItem, String> {
        let item = {
            let mut inner = self.inner.lock_or_recover();
            let item_idx = inner
                .items
                .iter()
                .position(|i| i.id == item_id)
                .ok_or_else(|| format!("item not found: {item_id}"))?;
            if inner.items[item_idx].bot_id != bot_id {
                return Err(format!("item {item_id} does not belong to bot {bot_id}"));
            }
            let removed = inner.delivery_queue.remove_for_item_bot(bot_id, item_id);
            let should_clear = inner.items[item_idx]
                .answer_delivery
                .as_ref()
                .is_some_and(|d| {
                    matches!(
                        d.state,
                        AnswerDeliveryState::Queued | AnswerDeliveryState::Failed
                    )
                });
            if should_clear {
                inner.items[item_idx].answer_delivery = None;
            }
            let cloned = inner.items[item_idx].clone();
            if should_clear {
                self.persist_items_locked(&inner)?;
            }
            if removed > 0 {
                self.persist_runtime_state_locked(&inner)?;
            }
            cloned
        };
        self.emit_changed("item_answer_discarded");
        Ok(item)
    }

    /// Owner "Run now" on an open item: mark it `working`, log the request, and
    /// wake the bot's session with the item context (mirrors `answer_item`).
    pub fn run_item(&self, item_id: &str) -> Result<BotItem, String> {
        let now = now_ms();
        let (item, target_session_id, wake_prompt) = {
            let mut inner = self.inner.lock_or_recover();
            let item_idx = inner
                .items
                .iter()
                .position(|i| i.id == item_id)
                .ok_or_else(|| format!("item not found: {item_id}"))?;

            let bot_id = inner.items[item_idx].bot_id.clone();
            let stored_session_id = inner.items[item_idx]
                .session_id
                .clone()
                .unwrap_or_default();
            let target_session_id = inner
                .bots
                .iter()
                .find(|b| b.id == bot_id)
                .map(|b| resolve_delivery_session(b, &stored_session_id))
                .unwrap_or_default();

            let item = &mut inner.items[item_idx];
            if item.status.is_terminal() {
                return Err(format!("item {item_id} is already closed"));
            }

            let previous_status = item.status.as_str();
            item.status = BotItemStatus::Working;
            item.wait_kind = None;
            item.wait_reason = None;
            item.resume_at = None;
            item.waiting_check_back_at = None;
            item.resolved_at = None;
            item.snoozed_until = None;
            item.updated_at = now;
            item.updates.push(BotItemUpdate {
                id: mt_host::mint_id("upd"),
                author: BotItemAuthor::Owner,
                text: "Run now".to_string(),
                status: Some(BotItemStatus::Working),
                created_at: now,
                attachments: Vec::new(),
            });

            let description = item.description.trim().to_string();
            let details = if description.is_empty() {
                String::new()
            } else {
                format!("Details:\n{description}\n\n")
            };
            let wake_prompt = format!(
                "[Owner asked you to run this item now]\nItem: \"{}\" (id: {})\nPrevious status: {previous_status}\n\n{details}Do the work now, then update the item status (`done` when finished, `needs_you` if you need a decision).",
                item.title, item.id
            );


            let cloned = item.clone();
            self.persist_items_locked(&inner)?;
            (cloned, target_session_id, wake_prompt)
        };

        self.emit_changed("item_ran");

        let delivered = if !target_session_id.is_empty() {
            self.deliver_or_queue_attachments(
                &item.bot_id,
                &target_session_id,
                BotDeliveryKind::ItemAnswer,
                Some(item.id.clone()),
                wake_prompt.clone(),
                Vec::new(),
                false,
            )
        } else {
            false
        };

        self.emit_wake(BotWakeEvent {
            bot_id: item.bot_id.clone(),
            session_id: target_session_id,
            item_id: item.id.clone(),
            prompt: wake_prompt,
            delivered,
        });

        Ok(item)
    }

    pub fn link_item(
        &self,
        bot_id: Option<&str>,
        input: BotItemLinkInput,
    ) -> Result<BotItem, (u16, String)> {
        if input.kind == BotItemLinkKind::Unknown {
            return Err((
                400,
                "unsupported link kind; allowed: worker, pull_request, worktree".to_string(),
            ));
        }
        let target_ref = input.r#ref.trim().to_string();
        if target_ref.is_empty() {
            return Err((400, "link ref cannot be empty".to_string()));
        }
        let label = clean_opt(input.label);
        let url = clean_opt(input.url);
        let now = now_ms();

        let (item, changed) = {
            let mut inner = self.inner.lock_or_recover();
            let Some(item) = inner.items.iter_mut().find(|i| i.id == input.item_id) else {
                return Err((404, format!("item not found: {}", input.item_id)));
            };
            if let Some(expected_bot) = bot_id {
                if item.bot_id != expected_bot {
                    return Err((
                        403,
                        format!(
                            "item {} does not belong to bot {}",
                            input.item_id, expected_bot
                        ),
                    ));
                }
            }

            let mut changed = false;
            if let Some(existing) = item
                .links
                .iter_mut()
                .find(|l| l.kind == input.kind && l.r#ref == target_ref)
            {
                if label.is_some() && existing.label != label {
                    existing.label = label;
                    changed = true;
                }
                if url.is_some() && existing.url != url {
                    existing.url = url;
                    changed = true;
                }
            } else {
                item.links.push(BotItemLink {
                    kind: input.kind,
                    r#ref: target_ref,
                    label,
                    url,
                    linked_at: now,
                });
                changed = true;
            }

            if changed {
                item.updated_at = now;
            }
            let cloned = item.clone();
            if changed {
                self.persist_items_locked(&inner)
                    .map_err(|e| (500, e))?;
            }
            (cloned, changed)
        };

        if changed {
            self.emit_changed("item_updated");
        }
        Ok(item)
    }

    pub fn unlink_item(
        &self,
        bot_id: Option<&str>,
        item_id: &str,
        kind: BotItemLinkKind,
        r#ref: &str,
    ) -> Result<BotItem, (u16, String)> {
        if kind == BotItemLinkKind::Unknown {
            return Err((
                400,
                "unsupported link kind; allowed: worker, pull_request, worktree".to_string(),
            ));
        }
        let target_ref = r#ref.trim();
        if target_ref.is_empty() {
            return Err((400, "link ref cannot be empty".to_string()));
        }
        let now = now_ms();

        let (item, changed) = {
            let mut inner = self.inner.lock_or_recover();
            let Some(item) = inner.items.iter_mut().find(|i| i.id == item_id) else {
                return Err((404, format!("item not found: {item_id}")));
            };
            if let Some(expected_bot) = bot_id {
                if item.bot_id != expected_bot {
                    return Err((
                        403,
                        format!("item {item_id} does not belong to bot {expected_bot}"),
                    ));
                }
            }

            let before = item.links.len();
            item.links
                .retain(|l| !(l.kind == kind && l.r#ref == target_ref));
            let changed = item.links.len() != before;
            if changed {
                item.updated_at = now;
            }
            let cloned = item.clone();
            if changed {
                self.persist_items_locked(&inner)
                    .map_err(|e| (500, e))?;
            }
            (cloned, changed)
        };

        if changed {
            self.emit_changed("item_updated");
        }
        Ok(item)
    }

    pub fn link_worker_to_item(
        &self,
        bot_id: &str,
        item_id: &str,
        worker_id: &str,
        label: Option<&str>,
    ) -> Result<BotItem, (u16, String)> {
        self.link_item(
            Some(bot_id),
            BotItemLinkInput {
                item_id: item_id.to_string(),
                kind: BotItemLinkKind::Worker,
                r#ref: worker_id.to_string(),
                label: label.map(ToOwned::to_owned),
                url: None,
            },
        )
    }

    pub fn delete_item(&self, item_id: &str) -> Result<(), String> {
        {
            let mut inner = self.inner.lock_or_recover();
            let before = inner.items.len();
            inner.items.retain(|i| i.id != item_id);
            if inner.items.len() == before {
                return Err(format!("item not found: {item_id}"));
            }
            self.persist_items_locked(&inner)?;
            if inner.delivery_queue.remove_for_item(item_id) > 0 {
                let _ = self.persist_runtime_state_locked(&inner);
            }
        }
        self.emit_changed("item_deleted");
        Ok(())
    }
}

fn item_linked_to_enabled_automation(item: &BotItem, automations: &[BotAutomation], runs: &[BotAutomationRun]) -> bool {
    automations.iter().any(|auto| {
        if !auto.enabled || auto.bot_id != item.bot_id {
            return false;
        }
        let extra_match = ["itemId", "item_id", "linkedItemId", "linked_item_id", "sourceItemId", "source_item_id"]
            .iter()
            .any(|key| auto.extra.get(*key).and_then(|v| v.as_str()).is_some_and(|id| id.trim() == item.id));
        let list_match = ["itemIds", "item_ids"].iter().any(|key| {
            auto.extra
                .get(*key)
                .and_then(|v| v.as_array())
                .is_some_and(|ids| ids.iter().any(|id| id.as_str().is_some_and(|s| s.trim() == item.id)))
        });
        extra_match
            || list_match
            || auto.title.contains(&item.id)
            || auto.prompt.contains(&item.id)
            || runs.iter().any(|run| run.automation_id == auto.id && run.item_id.as_deref() == Some(item.id.as_str()))
    })
}

fn waiting_check_back_prompt(item: &BotItem) -> String {
    format!(
        "[Waiting check-back: item \"{}\" (id: {}) has been Waiting for 3 days]\nRe-check the waiting condition now. If it is satisfied, advance the item and update its status; if you are still blocked, update the item or escalate it to `needs_you` with a clear question.",
        item.title, item.id
    )
}

#[cfg(test)]
mod waiting_check_back_tests {
    use super::*;
    use crate::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
    use crate::types::{
        BotAutomationCreateInput, BotAutomationUpdateInput, BotCreateInput, BotItemCreateInput,
        BotItemUpdateInput, BotScheduleKind,
    };
    use std::path::PathBuf;
    use std::sync::Arc;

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
            "mt-bots-waiting-cb-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_service(dir: &std::path::Path) -> Arc<BotsService> {
        BotsService::new_for_test(dir.to_path_buf(), Arc::new(NoopRunner))
    }

    fn create_bot(svc: &BotsService, name: &str) -> BotRecord {
        svc.create_bot(BotCreateInput {
            name: name.to_string(),
            create_suggested_automations: Some(false),
            ..Default::default()
        })
        .unwrap()
    }

    fn make_waiting_item(svc: &BotsService, bot_id: &str, title: &str, updated_at: u64) -> BotItem {
        let item = svc
            .create_item(BotItemCreateInput {
                bot_id: bot_id.to_string(),
                session_id: None,
                title: title.to_string(),
                status: Some(BotItemStatus::Working),
                ..Default::default()
            })
            .unwrap();
        let waiting = svc
            .update_item(BotItemUpdateInput {
                id: item.id.clone(),
                status: Some(BotItemStatus::Waiting),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(waiting.wait_kind, Some(BotItemWaitKind::Manual));
        let mut inner = svc.inner.lock_or_recover();
        let stored = inner.items.iter_mut().find(|i| i.id == item.id).unwrap();
        stored.updated_at = updated_at;
        stored.waiting_check_back_at = None;
        stored.clone()
    }

    #[test]
    fn triggers_once_after_72h_and_persists_marker_update_and_delivery() {
        let dir = temp_dir("once");
        let svc = make_service(&dir);
        let bot = create_bot(&svc, "Waiting Bot");
        let base = 1_800_000_000_000u64;
        let item = make_waiting_item(&svc, &bot.id, "Blocked on review", base);
        let due = base + WAITING_CHECK_BACK_AFTER_MS;

        // 1 ms before 72h -> nothing.
        assert_eq!(svc.sweep_waiting_check_backs(due - 1), 0);
        let untouched = svc.get_item(&item.id).unwrap();
        assert_eq!(untouched.waiting_check_back_at, None);
        assert!(untouched.updates.is_empty());

        // Exactly 72h -> one check-back, marker + audit update + queued delivery.
        assert_eq!(svc.sweep_waiting_check_backs(due), 1);
        let sent = svc.get_item(&item.id).unwrap();
        assert_eq!(sent.waiting_check_back_at, Some(due));
        assert_eq!(sent.updates.len(), 1);
        assert_eq!(sent.updates[0].author, BotItemAuthor::System);
        assert!(sent.updates[0].text.to_lowercase().contains("check-back"));
        let snap = svc.snapshot();
        let queued: Vec<_> = snap
            .queued_deliveries
            .iter()
            .filter(|d| d.item_id.as_deref() == Some(item.id.as_str()))
            .collect();
        assert_eq!(queued.len(), 1);
        assert!(queued[0].prompt.contains(&item.id));
        assert!(queued[0].prompt.to_lowercase().contains("waiting condition"));

        // Same cycle never fires again.
        assert_eq!(svc.sweep_waiting_check_backs(due + 60_000), 0);
        assert_eq!(svc.get_item(&item.id).unwrap().updates.len(), 1);

        // Marker and audit update survive reload from disk.
        let reloaded_svc = make_service(&dir);
        let reloaded = reloaded_svc.get_item(&item.id).unwrap();
        assert_eq!(reloaded.waiting_check_back_at, Some(due));
        assert_eq!(reloaded.updates.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resets_when_owner_or_bot_updates_and_when_reentering_waiting() {
        let dir = temp_dir("reset");
        let svc = make_service(&dir);
        let bot = create_bot(&svc, "Reset Bot");
        let base = 1_800_000_000_000u64;
        let item = make_waiting_item(&svc, &bot.id, "Wait then update", base);
        let due = base + WAITING_CHECK_BACK_AFTER_MS;

        assert_eq!(svc.sweep_waiting_check_backs(due), 1);
        assert_eq!(svc.get_item(&item.id).unwrap().waiting_check_back_at, Some(due));

        // Bot update note resets the check-back marker for a fresh cycle.
        svc.update_item(BotItemUpdateInput {
            id: item.id.clone(),
            note: Some("Bot re-confirmed the blocker".to_string()),
            author: Some(BotItemAuthor::Bot),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(svc.get_item(&item.id).unwrap().waiting_check_back_at, None);

        // Leave Waiting -> reset; re-enter Waiting -> reset to a fresh cycle.
        svc.update_item(BotItemUpdateInput {
            id: item.id.clone(),
            status: Some(BotItemStatus::Working),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(svc.get_item(&item.id).unwrap().waiting_check_back_at, None);
        assert_eq!(svc.get_item(&item.id).unwrap().wait_kind, None);

        svc.update_item(BotItemUpdateInput {
            id: item.id.clone(),
            status: Some(BotItemStatus::Waiting),
            ..Default::default()
        })
        .unwrap();
        let reentered = svc.get_item(&item.id).unwrap();
        assert_eq!(reentered.wait_kind, Some(BotItemWaitKind::Manual));
        assert_eq!(reentered.waiting_check_back_at, None);

        // Age the new Waiting cycle and verify it can fire again.
        {
            let mut inner = svc.inner.lock_or_recover();
            let stored = inner.items.iter_mut().find(|i| i.id == item.id).unwrap();
            stored.updated_at = base;
        }
        let next_due = due + WAITING_CHECK_BACK_THROTTLE_MS;
        assert_eq!(svc.sweep_waiting_check_backs(next_due), 1);
        assert_eq!(svc.get_item(&item.id).unwrap().waiting_check_back_at, Some(next_due));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_usage_limit_and_items_linked_to_enabled_automations() {
        let dir = temp_dir("skip");
        let svc = make_service(&dir);
        let bot = create_bot(&svc, "Skip Bot");
        let base = 1_800_000_000_000u64;
        let due = base + WAITING_CHECK_BACK_AFTER_MS;

        // UsageLimit waits already have resume_at and are skipped.
        let limited = make_waiting_item(&svc, &bot.id, "Limited wait", base);
        {
            let mut inner = svc.inner.lock_or_recover();
            let stored = inner.items.iter_mut().find(|i| i.id == limited.id).unwrap();
            stored.wait_kind = Some(BotItemWaitKind::UsageLimit);
            stored.resume_at = Some(due + 60_000);
        }
        assert_eq!(svc.sweep_waiting_check_backs(due), 0);
        assert_eq!(svc.get_item(&limited.id).unwrap().waiting_check_back_at, None);

        // Item referenced by an enabled automation prompt is skipped.
        let linked = make_waiting_item(&svc, &bot.id, "Automation-covered wait", base);
        let auto = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot.id.clone(),
                title: "Follow up on item".to_string(),
                prompt: format!("Follow up on item {}", linked.id),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "24h".to_string(),
                enabled: Some(true),
            })
            .unwrap();
        assert_eq!(svc.sweep_waiting_check_backs(due), 0);
        assert_eq!(svc.get_item(&linked.id).unwrap().waiting_check_back_at, None);

        // Disabling the automation lets the check-back fire.
        svc.update_automation(BotAutomationUpdateInput {
            id: auto.id.clone(),
            enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(svc.sweep_waiting_check_backs(due), 1);
        assert_eq!(svc.get_item(&linked.id).unwrap().waiting_check_back_at, Some(due));

        // Also recognize explicit item linkage stored in automation extra.
        let bot2 = create_bot(&svc, "Extra Link Bot");
        let extra_linked = make_waiting_item(&svc, &bot2.id, "Extra-linked wait", base);
        let auto2 = svc
            .create_automation(BotAutomationCreateInput {
                bot_id: bot2.id.clone(),
                title: "Timer".to_string(),
                prompt: "Check later".to_string(),
                kind: None,
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "24h".to_string(),
                enabled: Some(true),
            })
            .unwrap();
        {
            let mut inner = svc.inner.lock_or_recover();
            let stored_auto = inner.automations.iter_mut().find(|a| a.id == auto2.id).unwrap();
            stored_auto.extra.insert("itemId".to_string(), serde_json::json!(extra_linked.id));
        }
        assert_eq!(svc.sweep_waiting_check_backs(due), 0);
        assert_eq!(svc.get_item(&extra_linked.id).unwrap().waiting_check_back_at, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn throttles_check_back_deliveries_per_bot_for_15_minutes() {
        let dir = temp_dir("throttle");
        let svc = make_service(&dir);
        let bot = create_bot(&svc, "Throttle Bot");
        let base = 1_800_000_000_000u64;
        let due = base + WAITING_CHECK_BACK_AFTER_MS;
        let first = make_waiting_item(&svc, &bot.id, "First wait", base);
        let second = make_waiting_item(&svc, &bot.id, "Second wait", base);

        // Both items are due, but only one check-back is delivered for the bot.
        assert_eq!(svc.sweep_waiting_check_backs(due), 1);
        let first_after = svc.get_item(&first.id).unwrap();
        let second_after = svc.get_item(&second.id).unwrap();
        let triggered = [&first_after, &second_after]
            .into_iter()
            .filter(|i| i.waiting_check_back_at == Some(due))
            .count();
        assert_eq!(triggered, 1);
        let (sent_id, pending_id) = if first_after.waiting_check_back_at.is_some() {
            (&first.id, &second.id)
        } else {
            (&second.id, &first.id)
        };
        assert_eq!(svc.get_item(pending_id).unwrap().waiting_check_back_at, None);

        // 14m59s later still throttled for this bot.
        assert_eq!(svc.sweep_waiting_check_backs(due + WAITING_CHECK_BACK_THROTTLE_MS - 1), 0);
        assert_eq!(svc.get_item(pending_id).unwrap().waiting_check_back_at, None);

        // At exactly 15m the pending item fires; the already-sent item never repeats.
        let next_at = due + WAITING_CHECK_BACK_THROTTLE_MS;
        assert_eq!(svc.sweep_waiting_check_backs(next_at), 1);
        assert_eq!(svc.get_item(pending_id).unwrap().waiting_check_back_at, Some(next_at));
        assert_eq!(svc.get_item(sent_id).unwrap().waiting_check_back_at, Some(due));

        // Another bot is not throttled by this bot's delivery.
        let bot2 = create_bot(&svc, "Other Bot");
        let other = make_waiting_item(&svc, &bot2.id, "Other wait", base);
        assert_eq!(svc.sweep_waiting_check_backs(next_at), 1);
        assert_eq!(svc.get_item(&other.id).unwrap().waiting_check_back_at, Some(next_at));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_item_json_deserializes_without_waiting_check_back_at() {
        let legacy = serde_json::json!({
            "id": "item-legacy",
            "botId": "bot-1",
            "title": "Old waiting item",
            "status": "waiting",
            "priority": "normal",
            "createdAt": 100,
            "updatedAt": 200
        });
        let item: BotItem = serde_json::from_value(legacy).unwrap();
        assert_eq!(item.waiting_check_back_at, None);
        let serialized = serde_json::to_value(&item).unwrap();
        assert!(serialized.get("waitingCheckBackAt").is_none());

        let mut stamped = item;
        stamped.waiting_check_back_at = Some(12345);
        let serialized = serde_json::to_value(&stamped).unwrap();
        assert_eq!(serialized["waitingCheckBackAt"], 12345);
    }
}
