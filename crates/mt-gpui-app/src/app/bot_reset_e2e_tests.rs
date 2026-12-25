use super::*;

#[test]
fn e2e_14_bot_reset_main_rebinds_open_main_slot_and_survives_tab_switch() {
    use crate::chat::workspace_sessions::{bot_chat_slot_matches, plan_tab_close};
    let mut driver = HeadlessIntegrationDriver::new("bot-reset-rebind");
    let bot_id = "bot_alpha".to_string();
    let old_ctx = driver
        .bots
        .thread_context(&bot_id, "bsess_alpha")
        .expect("fixture old Main");
    let old_main_id = old_ctx.thread_id.clone();

    // Old Main slot is open and holds the pre-reset transcript/model.
    let old_launch = BotChatLaunch {
        bot_id: bot_id.clone(),
        bot_name: old_ctx.bot_name.clone(),
        agent: old_ctx.agent.clone(),
        cwd: old_ctx.cwd.clone(),
        title: old_ctx.title.clone(),
        title_auto: old_ctx.title_auto,
        thread_id: old_main_id.clone(),
        conversation_id: "conv-old-main".into(),
        provider: Some("google".into()),
        model: Some("gemini-helium".into()),
        effort: old_ctx.effort.clone(),
        permission: old_ctx.permission.clone(),
        initial_prompt: None,
        persona: None,
        worker_id: None,
        is_main: true,
    };
    let (old_state, _) = bot_thread_launch(
        &old_launch,
        AgentKind::Pi,
        &old_main_id,
        &old_ctx.cwd,
        "conv-old-main",
        true,
        true,
    );
    let mut old_slot = HeadlessChatSlot::new(old_state);
    old_slot.bot_is_main = true;
    old_slot.chat_state.set_messages(vec![
        ChatMessage::new(Role::User, "old b022513 topic").with_status(MessageStatus::Complete),
    ]);
    driver.chat_slots.clear();
    driver.chat_slots.push(old_slot);
    driver.active_chat_index = 0;

    // New Main resolves to a different model after the bot's model changes.
    driver
        .bots_backend
        .update_bot(mt_plugin_bots::types::BotUpdateInput {
            id: bot_id.clone(),
            model: Some(Some("kimi-k3.2-flash".into())),
            ..Default::default()
        })
        .expect("update bot model");
    driver.bots.run_sync(&driver.bots_backend, BotsAction::Refresh, NOW_MS);
    let _ = driver.bots.take_events();

    // UI Reset Main outcome queues Close(old) before Open(new).
    driver.bots.run_sync(
        &driver.bots_backend,
        BotsAction::ResetMainSession { bot_id: bot_id.clone() },
        NOW_MS,
    );
    assert!(driver.bots.error.is_none(), "{:?}", driver.bots.error);
    let new_main_id = driver
        .bots
        .selected_bot()
        .unwrap()
        .main_session_id_resolved()
        .expect("new Main")
        .to_string();
    assert_ne!(new_main_id, old_main_id);
    let events = driver.bots.take_events();
    let close_at = events
        .iter()
        .position(|e| matches!(e, BotsViewEvent::CloseBotChat { session_id } if session_id == &old_main_id))
        .expect("close old Main event");
    let open_at = events
        .iter()
        .position(|e| matches!(e, BotsViewEvent::OpenBotChat { bot_id: b, session_id } if b == &bot_id && session_id == &new_main_id))
        .expect("open new Main event");
    assert!(close_at < open_at, "events: {events:?}");

    // Process Close(old): archived Main slot must be removable despite bot_is_main.
    let descriptors: Vec<SlotCloseDescriptor<'_>> = driver
        .chat_slots
        .iter()
        .map(|slot| SlotCloseDescriptor {
            tab_id: slot.state.tab_id.as_str(),
            side: slot.state.side,
            side_parent: slot.state.side_parent.as_deref(),
            side_ordinal: slot.state.side_ordinal,
            bot_is_main: slot.bot_is_main,
        })
        .collect();
    let old_index = driver
        .chat_slots
        .iter()
        .position(|slot| slot.state.tab_id == old_main_id)
        .expect("old slot");
    assert!(matches!(
        plan_tab_close(&descriptors, old_index, true),
        TabClosePlan::ResetLastSlot { .. } | TabClosePlan::Remove { .. }
    ));
    driver.chat_slots.remove(old_index);

    // Process Open(new): fresh Main slot binds to the new thread and model.
    let new_ctx = driver
        .bots
        .thread_context(&bot_id, &new_main_id)
        .expect("new Main context");
    let new_launch = BotChatLaunch {
        bot_id: bot_id.clone(),
        bot_name: new_ctx.bot_name.clone(),
        agent: new_ctx.agent.clone(),
        cwd: new_ctx.cwd.clone(),
        title: new_ctx.title.clone(),
        title_auto: new_ctx.title_auto,
        thread_id: new_main_id.clone(),
        conversation_id: new_ctx.conversation_id.clone(),
        provider: new_ctx.provider.clone(),
        model: new_ctx.model.clone(),
        effort: new_ctx.effort.clone(),
        permission: new_ctx.permission.clone(),
        initial_prompt: None,
        persona: None,
        worker_id: None,
        is_main: new_ctx.is_main,
    };
    let (new_state, _) = bot_thread_launch(
        &new_launch,
        AgentKind::Pi,
        &new_main_id,
        &new_ctx.cwd,
        "11111111-1111-4111-8111-111111111111",
        false,
        false,
    );
    let mut new_slot = HeadlessChatSlot::new(new_state);
    new_slot.bot_is_main = new_ctx.is_main;
    new_slot.chat_state.set_messages(new_slot.state.messages.clone());
    driver.chat_slots.push(new_slot);
    let new_index = driver.chat_slots.len() - 1;
    driver.active_chat_index = new_index;
    assert!(driver.chat_slots.iter().all(|s| s.state.tab_id != old_main_id));
    {
        let active = &mut driver.chat_slots[new_index];
        assert_eq!(active.state.tab_id, new_main_id);
        assert_eq!(active.state.model.as_deref(), Some("kimi-k3.2-flash"));
        assert!(active.chat_state.messages().is_empty(), "old Main messages must not leak");

        // New Main message appends normally.
        active
            .state
            .messages
            .push(ChatMessage::new(Role::User, "new main message").with_status(MessageStatus::Complete));
        active.chat_state.set_messages(active.state.messages.clone());
        assert_eq!(active.chat_state.messages().len(), 1);
        assert_eq!(active.chat_state.messages()[0].text, "new main message");
    }

    // Switching away to another chat tab hides Main (renderer does not fall
    // back to any bot tab); focusing the new Main slot shows it again unchanged.
    let mut other = ChatSessionState::new("gpui_other", AgentKind::Pi, &new_ctx.cwd);
    other.title = "Other".into();
    let other_slot = HeadlessChatSlot::new(other);
    driver.chat_slots.push(other_slot);
    let other_index = driver.chat_slots.len() - 1;
    driver.active_chat_index = other_index;
    let bindings: Vec<crate::chat::BotBindingSnapshot> = driver
        .chat_slots
        .iter()
        .filter_map(|slot| {
            slot.state.bot_id.as_ref().map(|bid| {
                (
                    bid.clone(),
                    slot.state.tab_id.clone(),
                    slot.state.conversation_id.clone(),
                    slot.state.title.clone(),
                    slot.state.title_auto,
                )
            })
        })
        .collect();
    let active_id = driver.chat_slots[other_index].state.tab_id.clone();
    assert!(!bot_chat_slot_matches(Some(&active_id), &bindings, &bot_id, &new_main_id));
    driver.active_chat_index = new_index;
    let active_id = driver.chat_slots[new_index].state.tab_id.clone();
    assert!(bot_chat_slot_matches(Some(&active_id), &bindings, &bot_id, &new_main_id));
    assert_eq!(driver.chat_slots[new_index].state.model.as_deref(), Some("kimi-k3.2-flash"));
    assert_eq!(driver.chat_slots[new_index].chat_state.messages().len(), 1);
    assert_eq!(driver.chat_slots[new_index].chat_state.messages()[0].text, "new main message");
}
