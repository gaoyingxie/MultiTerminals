//! Items, their answers and their links.
//!
//! Split out of `lib.rs`; see `service/mod.rs` for the layout.

use crate::*;
use super::core::resolve_delivery_session;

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

    pub fn answer_item(
        &self,
        item_id: &str,
        answer: &str,
        hold: bool,
        attachments: Vec<BotItemAttachmentInput>,
    ) -> Result<BotItem, String> {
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
            let original_question = item.question.as_ref().map(|q| q.prompt.clone());
            item.owner_answer = Some(trimmed.to_string());
            item.status = BotItemStatus::Working;
            item.wait_kind = None;
            item.wait_reason = None;
            item.resume_at = None;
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


            let wake_prompt = match original_question {
                Some(q) => format!(
                    "[Owner answered your question on item \"{}\" (id: {})]\nQuestion: {q}\nOwner answer: {trimmed}\n\nContinue working on this item and update its status when finished.",
                    item.title, item.id
                ),
                None => format!(
                    "[Owner replied on item \"{}\" (id: {})]\nOwner answer: {trimmed}\n\nContinue working on this item and update its status when finished.",
                    item.title, item.id
                ),
            };

            let cloned = item.clone();
            self.persist_items_locked(&inner)?;
            (cloned, target_session_id, wake_prompt)
        };

        self.emit_changed("item_answered");

        let delivered = if !target_session_id.is_empty() {
            self.deliver_or_queue_attachments(
                &item.bot_id,
                &target_session_id,
                BotDeliveryKind::ItemAnswer,
                Some(item.id.clone()),
                wake_prompt.clone(),
                resolved_attachments.clone(),
                hold,
            )
        } else {
            false
        };

        let wake_event_prompt = format_delivery_with_attachments(&wake_prompt, &resolved_attachments);
        self.emit_wake(BotWakeEvent {
            bot_id: item.bot_id.clone(),
            session_id: target_session_id,
            item_id: item.id.clone(),
            prompt: wake_event_prompt,
            delivered,
        });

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
