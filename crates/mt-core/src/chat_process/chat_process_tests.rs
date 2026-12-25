use super::catalog::{parse_codex_models_record, parse_models_record};
use super::observer::{apply_observation_to_status, observe_record, RecordObservation};
use super::single_turn::{
    activity_line, clip_head, codex_activity, note_activity, single_turn_cli_session_id,
    single_turn_spec, MAX_ACTIVITY_LINES, MAX_ACTIVITY_LINE_CHARS,
};
use super::spawn::apply_pi_cache_env;
use super::spec::codex_policy;
use super::threads::{
    emit_worker_usage_for_single_turn, note_codex_request, parse_record, track_codex_record,
    track_codex_record_for_surface, CodexRecord,
};
use super::wire::{claude_capability_env, codex_thread_request, codex_turn_request};
use super::*;

fn spec() -> ChatProcessSpec {
    ChatProcessSpec {
        tab_id: "tab-1".into(),
        cwd: ".".into(),
        agent: None,
        permission: None,
        session_file: None,
        session_id: Some("01a1c45c-e2c1-7771-b330-ca2c14e90719".into()),
        fork_from: None,
        fresh: None,
        provider: None,
        model: None,
        extra_args: Vec::new(),
        bot_id: None,
    }
}

fn claude() -> ChatProcessSpec {
    ChatProcessSpec {
        agent: Some("claude".into()),
        session_id: Some("8e74119c-3a07-4b1c-9caf-c55e8b24c309".into()),
        fresh: None,
        ..spec()
    }
}

#[test]
fn pi_processes_disable_the_shared_jiti_transform_cache() {
    let mut pi = std::process::Command::new("pi");
    apply_pi_cache_env(&mut pi, Agent::Pi);
    let value = pi
        .get_envs()
        .find(|(key, _)| *key == std::ffi::OsStr::new("JITI_FS_CACHE"))
        .and_then(|(_, value)| value);
    assert_eq!(value, Some(std::ffi::OsStr::new("false")));

    let mut claude = std::process::Command::new("claude");
    apply_pi_cache_env(&mut claude, Agent::Claude);
    assert!(claude
        .get_envs()
        .all(|(key, _)| key != std::ffi::OsStr::new("JITI_FS_CACHE")));
}

#[test]
fn a_new_session_is_bound_by_id() {
    assert_eq!(
        build_args(&spec()),
        vec![
            "--mode",
            "rpc",
            "--session-id",
            "01a1c45c-e2c1-7771-b330-ca2c14e90719"
        ]
    );
}

#[test]
fn resuming_uses_the_session_file_and_model_pairing() {
    let mut resume = spec();
    resume.session_id = None;
    resume.session_file = Some("C:/pi/sessions/a.jsonl".into());
    resume.provider = Some("openai".into());
    resume.model = Some("gpt-5".into());
    assert_eq!(
        build_args(&resume),
        vec![
            "--mode",
            "rpc",
            "--session",
            "C:/pi/sessions/a.jsonl",
            "--provider",
            "openai",
            "--model",
            "gpt-5"
        ]
    );
}

#[test]
fn forking_names_the_copy_and_leaves_the_source_alone() {
    // The pair is what makes "fork into another tab" one hop: `--fork` reads
    // the source, `--session-id` names the copy, and neither touches the
    // source process's file.
    let mut fork = spec();
    fork.session_id = Some("7f0d2a54-1b0e-4c55-9a38-0f0f0d1a2b3c".into());
    fork.fork_from = Some("01a1c45c-e2c1-7771-b330-ca2c14e90719".into());
    assert_eq!(
        build_args(&fork),
        vec![
            "--mode",
            "rpc",
            "--fork",
            "01a1c45c-e2c1-7771-b330-ca2c14e90719",
            "--session-id",
            "7f0d2a54-1b0e-4c55-9a38-0f0f0d1a2b3c"
        ]
    );
}

#[test]
fn claude_has_no_fork_flag() {
    let mut bad = claude();
    bad.fork_from = Some("01a1c45c-e2c1-7771-b330-ca2c14e90719".into());
    assert!(validate(&bad).is_err());
}

#[test]
fn a_fork_cannot_also_open_a_session_file() {
    let mut bad = spec();
    bad.session_id = None;
    bad.session_file = Some("C:/pi/sessions/a.jsonl".into());
    bad.fork_from = Some("01a1c45c-e2c1-7771-b330-ca2c14e90719".into());
    assert!(validate(&bad).is_err());
}

#[test]
fn reserved_flags_are_refused() {
    for flag in ["--print", "-p", "--resume", "--fork", "--mode", "--no-session"] {
        let mut bad = spec();
        bad.extra_args = vec![flag.into()];
        let error = validate(&bad).expect_err(flag);
        assert!(error.contains("Unsupported passthrough argument"), "{flag}: {error}");
    }
}

#[test]
fn an_extra_flag_may_not_be_a_prompt() {
    let mut bad = spec();
    bad.extra_args = vec!["hello".into()];
    assert!(validate(&bad).is_err());
}

#[test]
fn pi_thinking_takes_two_separate_args() {
    let mut ok = spec();
    ok.extra_args = vec!["--thinking".into(), "high".into()];
    assert!(validate(&ok).is_ok());
    let args = build_args(&ok);
    let idx = args.iter().position(|a| a == "--thinking").expect("--thinking present");
    assert_eq!(args.get(idx + 1).map(String::as_str), Some("high"));

    let mut missing_val = spec();
    missing_val.extra_args = vec!["--thinking".into()];
    assert!(validate(&missing_val).is_err());

    let mut trailing_prompt = spec();
    trailing_prompt.extra_args = vec!["--thinking".into(), "high".into(), "hello".into()];
    assert!(validate(&trailing_prompt).is_err());
}

#[test]
fn claude_effort_accepts_canonical_and_legacy_forms() {
    let mut canonical = claude();
    canonical.extra_args = vec!["--effort=max".into()];
    assert!(validate(&canonical).is_ok());
    assert_eq!(
        build_args(&canonical).last().map(String::as_str),
        Some("--effort=max")
    );

    let mut legacy = claude();
    legacy.extra_args = vec!["--effort".into(), "max".into()];
    assert!(validate(&legacy).is_ok());
    let args = build_args(&legacy);
    assert_eq!(
        &args[args.len() - 2..],
        &["--effort".to_string(), "max".to_string()]
    );

    for level in ["low", "medium", "high", "xhigh", "max"] {
        let mut ok = claude();
        ok.extra_args = vec![format!("--effort={level}")];
        assert!(validate(&ok).is_ok(), "canonical {level}");
        let mut legacy = claude();
        legacy.extra_args = vec!["--effort".into(), level.into()];
        assert!(validate(&legacy).is_ok(), "legacy {level}");
    }

    for arg in ["--effort=", "--effort=bogus", "--effort=-x"] {
        let mut bad = claude();
        bad.extra_args = vec![arg.into()];
        assert!(validate(&bad).is_err(), "{arg}");
    }
    let mut missing_val = claude();
    missing_val.extra_args = vec!["--effort".into()];
    assert!(validate(&missing_val).is_err());

    let mut flag_value = claude();
    flag_value.extra_args = vec!["--effort".into(), "--foo".into()];
    assert!(validate(&flag_value).is_err());

    let mut unknown_legacy = claude();
    unknown_legacy.extra_args = vec!["--effort".into(), "bogus".into()];
    assert!(validate(&unknown_legacy).is_err());

    for extra_args in [
        vec!["--effort=max".into(), "hello".into()],
        vec!["--effort".into(), "max".into(), "hello".into()],
    ] {
        let mut prompt = claude();
        prompt.extra_args = extra_args;
        let error = validate(&prompt).expect_err("positional prompt must stay rejected");
        assert!(error.contains("Extra arguments must be options"), "{error}");
    }
}

#[test]
fn validator_enforces_per_agent_effort_and_thinking_matrix() {
    for level in PI_EFFORT_LEVELS {
        let mut pi = spec();
        pi.extra_args = vec!["--thinking".into(), (*level).into()];
        assert!(validate(&pi).is_ok(), "pi thinking {level}");
    }
    for extra_args in [
        vec!["--thinking=high"],
        vec!["--thinking", "bogus"],
        vec!["--thinking"],
        vec!["--thinking", "--foo"],
        vec!["--thinking", "low", "--thinking", "high"],
        vec!["--effort=high"],
        vec!["--effort", "high"],
        vec!["--effort"],
    ] {
        let mut bad = spec();
        bad.extra_args = extra_args.iter().map(|arg| arg.to_string()).collect();
        assert!(validate(&bad).is_err(), "pi should reject {extra_args:?}");
    }

    for level in CLAUDE_EFFORT_LEVELS {
        for extra_args in [
            vec![format!("--effort={level}")],
            vec!["--effort".to_string(), (*level).to_string()],
        ] {
            let mut ok = claude();
            ok.extra_args = extra_args;
            assert!(validate(&ok).is_ok(), "claude effort {level}");
        }
    }
    let mut trimmed = claude();
    trimmed.extra_args = vec!["--effort= high ".into()];
    assert!(validate(&trimmed).is_ok());
    for extra_args in [
        vec!["--effort=high", "--effort=low"],
        vec!["--effort=high", "--effort", "low"],
        vec!["--effort", "high", "--effort", "low"],
        vec!["--thinking=high"],
        vec!["--thinking", "high"],
        vec!["--effort="],
        vec!["--effort", ""],
        vec!["--effort"],
    ] {
        let mut bad = claude();
        bad.extra_args = extra_args.iter().map(|arg| arg.to_string()).collect();
        assert!(validate(&bad).is_err(), "claude should reject {extra_args:?}");
    }

    let mut codex = spec();
    codex.agent = Some("codex".into());
    codex.session_id = Some("thread-1".into());
    for level in CODEX_EFFORT_LEVELS {
        let mut ok = codex.clone();
        ok.extra_args = vec![format!("--config=model_reasoning_effort={level}")];
        assert!(validate(&ok).is_ok(), "codex effort {level}");
        assert!(build_args(&ok)
            .iter()
            .any(|arg| arg == &format!("--config=model_reasoning_effort={level}")));
    }
    for extra_args in [
        vec!["--effort=high"],
        vec!["--effort", "high"],
        vec!["--effort"],
        vec!["--thinking=high"],
        vec!["--thinking", "high"],
        vec!["--config=model_reasoning_effort=max"],
        vec!["--config=model_reasoning_effort="],
        vec!["--config=model_reasoning_effort=high", "prompt"],
    ] {
        let mut bad = codex.clone();
        bad.extra_args = extra_args.iter().map(|arg| arg.to_string()).collect();
        assert!(validate(&bad).is_err(), "codex should reject {extra_args:?}");
    }
    let mut positional = codex.clone();
    positional.extra_args = vec!["--config=model_reasoning_effort=high".into(), "hello".into()];
    assert!(validate(&positional).is_err());
}

fn single_turn_request(
    agent: crate::host_spi::ChatAgentKind,
    policy: crate::execution_policy::SessionExecutionPolicy,
) -> crate::host_spi::SingleTurnRequest {
    crate::host_spi::SingleTurnRequest {
        agent,
        owner_id: "bot-1".into(),
        home_path: std::path::PathBuf::from("C:/work"),
        run_id: "run-1".into(),
        run_session_id: "botrun_run_1".into(),
        execution_policy: policy,
        prompt: "hello".into(),
        model: None,
        provider: None,
        effort: Some("high".into()),
        permission: "full".into(),
    }
}

#[test]
fn single_turn_specs_validate_for_all_agents_and_policies() {
    use crate::execution_policy::SessionExecutionPolicy;
    use crate::host_spi::ChatAgentKind;
    for agent in [ChatAgentKind::Pi, ChatAgentKind::Claude, ChatAgentKind::Codex] {
        for policy in [
            SessionExecutionPolicy::Full,
            SessionExecutionPolicy::ReadOnly,
            SessionExecutionPolicy::MemoryOnly,
        ] {
            let spec = single_turn_spec(&single_turn_request(agent, policy)).expect("single turn spec valid");
            assert!(validate(&spec).is_ok(), "{agent:?}/{policy:?}: {spec:?}");
            let args = build_args(&spec);
            match agent {
                ChatAgentKind::Pi => {
                    assert!(spec.permission.is_none());
                    assert!(args.windows(2).any(|pair| pair == ["--thinking", "high"]));
                }
                ChatAgentKind::Claude => {
                    assert!(args.iter().any(|arg| arg == "--effort=high"));
                    if policy == SessionExecutionPolicy::Full {
                        assert_eq!(spec.permission.as_deref(), Some("bypassPermissions"));
                    } else {
                        assert_eq!(spec.permission.as_deref(), Some("manual"));
                    }
                }
                ChatAgentKind::Codex => {
                    assert!(!args.iter().any(|arg| arg.starts_with("--effort")));
                    assert!(args.iter().any(|arg| arg == "--config=model_reasoning_effort=high"));
                    if policy == SessionExecutionPolicy::Full {
                        assert_eq!(spec.permission.as_deref(), Some("bypassPermissions"));
                    } else {
                        assert_eq!(spec.permission.as_deref(), Some("manual"));
                    }
                }
            }
        }
    }
}

#[test]
fn single_turn_normalizes_permissions_efforts_and_empty_fields() {
    use crate::execution_policy::SessionExecutionPolicy;
    use crate::host_spi::ChatAgentKind;

    let mut claude = single_turn_request(
        ChatAgentKind::Claude,
        SessionExecutionPolicy::Full,
    );
    claude.permission = " default ".into();
    claude.model = Some("  ".into());
    claude.effort = Some("xhigh".into());
    let spec = single_turn_spec(&claude).expect("claude spec valid");
    assert_eq!(spec.permission.as_deref(), Some("acceptEdits"));
    assert!(spec.model.is_none());
    assert_eq!(spec.extra_args, vec!["--effort=xhigh".to_string()]);
    assert!(validate(&spec).is_ok());

    let mut claude_bogus = single_turn_request(
        ChatAgentKind::Claude,
        SessionExecutionPolicy::Full,
    );
    claude_bogus.permission = "unknown".into();
    claude_bogus.effort = Some("bogus".into());
    let spec = single_turn_spec(&claude_bogus).expect("claude bogus spec valid");
    assert_eq!(spec.permission.as_deref(), Some("acceptEdits"));
    assert!(spec.extra_args.is_empty());
    assert!(validate(&spec).is_ok());

    let mut codex = single_turn_request(ChatAgentKind::Codex, SessionExecutionPolicy::Full);
    codex.effort = Some("max".into());
    codex.model = Some(" gpt-5 ".into());
    let spec = single_turn_spec(&codex).expect("codex spec valid");
    assert!(spec.extra_args.is_empty(), "max is invalid for Codex");
    assert_eq!(spec.model.as_deref(), Some("gpt-5"));
    assert!(validate(&spec).is_ok());

    let mut pi = single_turn_request(ChatAgentKind::Pi, SessionExecutionPolicy::Full);
    pi.model = Some("  ".into());
    pi.provider = Some("openai".into());
    pi.effort = Some("off".into());
    let spec = single_turn_spec(&pi).expect("pi spec valid");
    assert!(spec.model.is_none());
    assert!(spec.provider.is_none());
    assert_eq!(spec.extra_args, vec!["--thinking".to_string(), "off".to_string()]);
    assert!(validate(&spec).is_ok());

    let mut pi_valid_model = single_turn_request(ChatAgentKind::Pi, SessionExecutionPolicy::Full);
    pi_valid_model.model = Some("m".into());
    pi_valid_model.provider = Some("  ".into());
    let spec = single_turn_spec(&pi_valid_model).expect("pi valid model spec");
    assert_eq!(spec.model.as_deref(), Some("m"));
    assert!(spec.provider.is_none());
    assert!(validate(&spec).is_ok());
}

#[test]
fn a_provider_without_a_model_is_refused() {
    let mut bad = spec();
    bad.provider = Some("openai".into());
    assert!(validate(&bad).is_err());
}

#[test]
fn a_plain_chat_is_told_to_ask_in_cards_and_a_bot_chat_is_not() {
    // Claude and Codex take the rule as text; a Bot reads it from its preamble.
    let plain = agent_guidance(Agent::Claude, None, None, None, None)
        .expect("a person's chat gets guidance");
    assert!(plain.contains("AskUserQuestion"), "{plain}");
    assert!(plain.contains("option cards"), "{plain}");

    let bot = agent_guidance(Agent::Claude, None, None, Some("bot_test"), Some("bsess_1")).unwrap_or_default();
    assert!(
        !bot.contains("AskUserQuestion"),
        "a Bot chat must not be told twice: {bot}"
    );

    // Pi loads its guidance as extensions instead of a prompt argument.
    assert_eq!(agent_guidance(Agent::Pi, None, None, None, None), None);
}

#[test]
fn browser_prompt_is_gated_on_the_local_browser_being_open() {
    crate::host_spi::set_browser_open(false);
    assert!(!super::spawn::browser_prompt_enabled(None, false));
    assert!(!super::spawn::browser_prompt_enabled(Some("bot"), false));
    crate::host_spi::set_browser_open(true);
    assert!(super::spawn::browser_prompt_enabled(None, false));
    assert!(!super::spawn::browser_prompt_enabled(None, true));
    assert!(!super::spawn::browser_prompt_enabled(Some("bot"), false));
    crate::host_spi::set_browser_open(false);
}

#[test]
fn two_session_targets_are_refused() {
    let mut bad = spec();
    bad.session_file = Some("a.jsonl".into());
    assert!(validate(&bad).is_err());
}

#[test]
fn control_characters_and_quotes_are_refused() {
    let mut bad = spec();
    bad.session_id = Some("a\nb".into());
    assert!(validate(&bad).is_err());
    bad.session_id = Some("a\"b".into());
    assert!(validate(&bad).is_err());
}

#[test]
fn records_are_one_json_object_per_line() {
    let value = parse_record(r#"{"type":"get_state","id":"1"}"#).expect("valid");
    assert_eq!(value["id"], "1");
    assert!(parse_record("not json").is_err());
    assert!(parse_record("[1,2]").is_err());
    assert!(parse_record("").is_err());
}

#[test]
fn status_of_an_unknown_tab_is_none() {
    assert!(status("no-such-tab").is_none());
}

#[test]
fn a_new_claude_tab_creates_its_session_instead_of_resuming() {
    let mut spec = claude();
    spec.session_id = Some("8e74119c-3a07-4b1c-9caf-c55e8b24c309".into());
    spec.fresh = Some(true);
    assert!(validate(&spec).is_ok());
    let args = build_args(&spec);
    assert!(args.windows(2).any(|pair| pair == ["--session-id", "8e74119c-3a07-4b1c-9caf-c55e8b24c309"]));
    assert!(!args.iter().any(|arg| arg == "--resume"));
}

#[test]
fn claude_rejects_non_uuid_session_ids() {
    let mut bad = claude();
    bad.session_id = Some("botrun_run_abc".into());
    bad.fresh = Some(true);
    let error = validate(&bad).expect_err("non-UUID Claude session id");
    assert!(error.contains("UUID"), "{error}");
    bad.fresh = Some(false);
    assert!(validate(&bad).is_err());
}

#[test]
fn single_turn_claude_gets_a_uuid_not_the_synthetic_run_id() {
    let cli = single_turn_cli_session_id(true, "botrun_run_abc");
    assert!(crate::agent_session::is_agent_session_id(&cli));
    assert_ne!(cli, "botrun_run_abc");
    assert_eq!(
        single_turn_cli_session_id(false, "botrun_run_abc"),
        "botrun_run_abc"
    );
}
#[test]
fn claude_resumes_with_stream_json_framing() {
    let args = build_args(&claude());
    assert_eq!(
        &args[..13],
        [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--allow-dangerously-skip-permissions",
            "--permission-mode",
            "acceptEdits",
            "--permission-prompts",
            "host",
            "--permission-prompt-tool=stdio"
        ]
    );
    assert_eq!(
        &args[13..],
        ["--resume", "8e74119c-3a07-4b1c-9caf-c55e8b24c309"]
    );
}

#[test]
fn a_fresh_claude_session_has_no_resume_and_no_session_file() {
    let mut fresh = claude();
    fresh.session_id = None;
    assert!(validate(&fresh).is_ok());
    assert!(!build_args(&fresh).iter().any(|arg| arg == "--resume"));
}

#[test]
fn claude_chat_turns_off_the_capability_its_gateway_cannot_parse() {
    // The 422 this prevents: a `tool_addition` block in a resumed request
    // ("messages[N].content: missing field `tool`"). The wildcard matters —
    // the capability is looked up under the model with `[1m]` stripped.
    assert_eq!(claude_capability_env(None), "*=-mid_conv_tool_change");
    assert_eq!(claude_capability_env(Some("   ")), "*=-mid_conv_tool_change");
}

#[test]
fn a_users_own_capability_value_is_kept_and_ours_wins() {
    // Later entries overwrite earlier ones in Claude Code's parser, so the
    // value we append is the one that decides this capability. Dropping the
    // user's value would silently undo their own overrides.
    assert_eq!(
        claude_capability_env(Some("deepseek*=-fast_mode;")),
        "deepseek*=-fast_mode;*=-mid_conv_tool_change"
    );
    assert_eq!(
        claude_capability_env(Some("deepseek*=+mid_conv_tool_change")),
        "deepseek*=+mid_conv_tool_change;*=-mid_conv_tool_change"
    );
}

#[test]
fn claude_refuses_pi_only_fields_and_unknown_permissions() {
    let mut file = claude();
    file.session_file = Some("a.jsonl".into());
    assert!(validate(&file).is_err());

    let mut provider = claude();
    provider.provider = Some("anthropic".into());
    assert!(validate(&provider).is_err());

    let mut permission = claude();
    permission.permission = Some("root".into());
    assert!(validate(&permission).is_err());

    let mut pi_permission = spec();
    pi_permission.permission = Some("auto".into());
    assert!(validate(&pi_permission).is_err());
}

#[test]
fn claude_framing_flags_are_reserved() {
    for flag in [
        "--input-format",
        "--output-format",
        "--permission-mode",
        "--permission-prompt-tool",
        "--include-partial-messages",
        "--resume",
        "-p",
    ] {
        let mut bad = claude();
        bad.extra_args = vec![flag.into()];
        let error = validate(&bad).expect_err(flag);
        assert!(error.contains("Unsupported passthrough argument"), "{flag}: {error}");
    }
}

#[test]
fn an_unknown_agent_is_refused() {
    let mut bad = spec();
    bad.agent = Some("aider".into());
    assert!(validate(&bad).is_err());
}
#[test]
fn parse_models_record_handles_success_failure_and_noise() {
    assert!(parse_models_record("{not json").is_none());
    assert!(parse_models_record(r#"{"id":"other","success":true}"#).is_none());
    assert!(matches!(
        parse_models_record(r#"{"id":"models","success":false}"#),
        Some(Err(()))
    ));
    let ok = parse_models_record(
        r#"{"id":"models","success":true,"data":{"models":[{"id":"sonnet"}]}}"#,
    );
    match ok {
        Some(Ok(models)) => assert_eq!(models.len(), 1),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn spec_equality_detects_launch_parameter_changes() {
    let a = claude();
    let mut b = claude();
    assert_eq!(a, b);
    b.permission = Some("plan".into());
    assert_ne!(a, b);
}

#[test]
fn observe_record_extracts_pi_turn_and_assistant_text() {
    assert_eq!(
        observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_start" })),
        RecordObservation::TurnStarted
    );
    // Intermediate `turn_end` inside a multi-tool loop must NOT trigger TurnEnded.
    assert_eq!(
        observe_record(Agent::Pi, &serde_json::json!({ "type": "turn_end" })),
        RecordObservation::None
    );
    assert_eq!(
        observe_record(
            Agent::Pi,
            &serde_json::json!({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "Finished review." }]
                }
            })
        ),
        RecordObservation::AssistantText("Finished review.".into())
    );
    assert_eq!(
        observe_record(
            Agent::Pi,
            &serde_json::json!({
                "type": "agent_end",
                "messages": [
                    { "role": "user", "content": "check" },
                    { "role": "assistant", "content": [{ "type": "text", "text": "Final answer" }] }
                ]
            })
        ),
        RecordObservation::TurnEnded {
            is_error: false,
            result_text: Some("Final answer".into())
        }
    );
}


#[test]
fn observe_record_extracts_claude_approval_and_result() {
    assert_eq!(
        observe_record(
            Agent::Claude,
            &serde_json::json!({
                "type": "control_request",
                "request": { "subtype": "can_use_tool", "tool_name": "Bash" }
            })
        ),
        RecordObservation::ApprovalRequested(Some("Bash".into()))
    );
    assert_eq!(
        observe_record(
            Agent::Claude,
            &serde_json::json!({
                "type": "result",
                "is_error": false,
                "result": "All 3 files look clean."
            })
        ),
        RecordObservation::TurnEnded {
            is_error: false,
            result_text: Some("All 3 files look clean.".into())
        }
    );
    assert_eq!(
        observe_record(
            Agent::Claude,
            &serde_json::json!({
                "type": "result",
                "is_error": true,
                "result": "Rate limit exceeded"
            })
        ),
        RecordObservation::TurnEnded {
            is_error: true,
            result_text: Some("Rate limit exceeded".into())
        }
    );
}

fn codex() -> ChatProcessSpec {
    ChatProcessSpec {
        agent: Some("codex".into()),
        session_id: Some("01a1c45c-e2c1-7771-b330-ca2c14e90719".into()),
        model: Some("gpt-5.1-codex".into()),
        ..spec()
    }
}

#[test]
fn codex_runs_the_app_server_on_this_process_pipes() {
    let mut chat = codex();
    chat.permission = Some("plan".into());
    chat.extra_args = vec!["--config=model_reasoning_effort=high".into()];
    assert!(validate(&chat).is_ok());
    // No `--model`: the model is a thread parameter, and the resume id is too.
    assert_eq!(
        build_args(&chat),
        vec![
            "app-server",
            "--listen",
            "stdio://",
            "--config=model_reasoning_effort=high"
        ]
    );
}

#[test]
fn codex_refuses_pi_only_fields_and_its_own_flags() {
    let mut file = codex();
    file.session_file = Some("rollout.jsonl".into());
    assert!(validate(&file).is_err());

    let mut fork = codex();
    fork.fork_from = Some("01a1c45c-e2c1-7771-b330-ca2c14e90719".into());
    assert!(validate(&fork).is_err());

    let mut provider = codex();
    provider.provider = Some("openai".into());
    assert!(validate(&provider).is_err());

    let mut permission = codex();
    permission.permission = Some("root".into());
    assert!(validate(&permission).is_err());

    // The app-server's own transport flags would replace ours; `--help` would exit.
    for flag in ["--listen", "--stdio", "--help", "-h"] {
        let mut bad = codex();
        bad.extra_args = vec![flag.into()];
        let error = validate(&bad).expect_err(flag);
        assert!(error.contains("Unsupported passthrough argument"), "{flag}: {error}");
    }

    let mut prompt = codex();
    prompt.extra_args = vec!["do the thing".into()];
    assert!(validate(&prompt).is_err());
}

#[test]
fn codex_policy_translates_the_shared_permission_modes() {
    // The same table as `codexPermissionConfig` in chat-codex.ts; a row that
    // drifted would open a tab and a worker on different sandboxes.
    assert_eq!(codex_policy(Some("bypassPermissions")), ("never", "danger-full-access"));
    assert_eq!(codex_policy(Some("auto")), ("never", "workspace-write"));
    assert_eq!(codex_policy(Some("dontAsk")), ("never", "workspace-write"));
    assert_eq!(codex_policy(Some("manual")), ("untrusted", "workspace-write"));
    assert_eq!(codex_policy(Some("plan")), ("on-request", "read-only"));
    assert_eq!(codex_policy(Some("acceptEdits")), ("on-request", "workspace-write"));
    assert_eq!(codex_policy(None), ("on-request", "workspace-write"));
}

#[test]
fn codex_thread_request_starts_unless_the_id_is_a_resumable_thread() {
    let instructions = "You are a worker.";
    let started = codex_thread_request(7, &codex(), Some(instructions));
    assert_eq!(started["method"], "thread/start");
    assert_eq!(started["params"]["cwd"], ".");
    assert_eq!(started["params"]["model"], "gpt-5.1-codex");
    assert_eq!(started["params"]["ephemeral"], false);
    assert_eq!(started["params"]["developerInstructions"], instructions);
    assert_eq!(started["params"]["approvalPolicy"], "on-request");
    assert_eq!(started["params"]["sandbox"], "workspace-write");

    // `fresh: false` means the surface says this thread exists; resume it by id.
    let mut resume = codex();
    resume.fresh = Some(false);
    let resumed = codex_thread_request(8, &resume, None);
    assert_eq!(resumed["method"], "thread/resume");
    assert_eq!(resumed["params"]["threadId"], "01a1c45c-e2c1-7771-b330-ca2c14e90719");
    assert!(resumed["params"].get("developerInstructions").is_none());

    // Anything that is not UUID-shaped cannot be a Codex thread id, so starting is
    // the only request that can succeed for a tab's own local id.
    let mut local = codex();
    local.fresh = Some(false);
    local.session_id = Some("tab-local-1".into());
    assert_eq!(codex_thread_request(9, &local, None)["method"], "thread/start");
}

#[test]
fn codex_turn_request_names_the_thread_and_tracks_it() {
    let request = codex_turn_request("s-1", "th-1", "check the diff");
    assert_eq!(request["method"], "turn/start");
    assert_eq!(request["params"]["threadId"], "th-1");
    assert_eq!(request["params"]["input"][0]["type"], "text");
    assert_eq!(request["params"]["input"][0]["text"], "check the diff");

    let mut status = Status::default();
    note_codex_request(&mut status, &request);
    assert_eq!(status.codex_thread_id.as_deref(), Some("th-1"));
    assert_eq!(status.codex_requests.len(), 1);
}

#[test]
fn observe_record_extracts_codex_turn_text_and_approvals() {
    assert_eq!(
        observe_record(Agent::Codex, &serde_json::json!({ "method": "turn/started" })),
        RecordObservation::TurnStarted
    );
    assert_eq!(
        observe_record(
            Agent::Codex,
            &serde_json::json!({
                "method": "item/completed",
                "params": { "item": { "type": "agentMessage", "text": "Done." } }
            })
        ),
        RecordObservation::AssistantText("Done.".into())
    );
    // A user message is not the agent's answer.
    assert_eq!(
        observe_record(
            Agent::Codex,
            &serde_json::json!({
                "method": "item/completed",
                "params": { "item": { "type": "userMessage", "text": "go" } }
            })
        ),
        RecordObservation::None
    );
    // Only a request with an id waits for an answer.
    let approval = serde_json::json!({
        "id": 4,
        "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th-1" }
    });
    assert_eq!(
        observe_record(Agent::Codex, &approval),
        RecordObservation::ApprovalRequested(Some(
            "item/commandExecution/requestApproval".into()
        ))
    );
    let notice = serde_json::json!({ "method": "item/commandExecution/requestApproval" });
    assert_eq!(observe_record(Agent::Codex, &notice), RecordObservation::None);
    assert_eq!(
        observe_record(
            Agent::Codex,
            &serde_json::json!({
                "method": "turn/completed",
                "params": { "turn": { "status": "failed", "error": { "message": "rate limited" } } }
            })
        ),
        RecordObservation::TurnEnded {
            is_error: true,
            result_text: Some("rate limited".into())
        }
    );
    assert_eq!(
        observe_record(
            Agent::Codex,
            &serde_json::json!({
                "method": "turn/completed",
                "params": { "turn": { "status": "completed" } }
            })
        ),
        RecordObservation::TurnEnded { is_error: false, result_text: None }
    );
}

#[test]
fn track_codex_record_learns_the_thread_and_ignores_other_ones() {
    let mut status = Status::default();
    assert_eq!(
        track_codex_record(
            &mut status,
            &serde_json::json!({ "method": "thread/started", "params": { "thread": { "id": "th-1" } } })
        ),
        CodexRecord::Ours
    );
    assert_eq!(status.codex_thread_id.as_deref(), Some("th-1"));

    // A sub-agent's or fork's turn is not this tab's turn.
    assert_eq!(
        track_codex_record(
            &mut status,
            &serde_json::json!({ "method": "turn/started", "params": { "threadId": "th-2" } })
        ),
        CodexRecord::Foreign
    );

    // The answer to `thread/start` names the same thread the notification did.
    note_codex_request(&mut status, &serde_json::json!({ "id": 9, "method": "thread/start", "params": {} }));
    assert_eq!(
        track_codex_record(&mut status, &serde_json::json!({ "id": 9, "result": { "thread": { "id": "th-9" } } })),
        CodexRecord::Ours
    );
    assert_eq!(status.codex_thread_id.as_deref(), Some("th-9"));
    assert!(status.codex_requests.is_empty());

    note_codex_request(&mut status, &serde_json::json!({ "id": 10, "method": "turn/start", "params": { "threadId": "th-9" } }));
    assert_eq!(
        track_codex_record(&mut status, &serde_json::json!({ "id": 10, "error": { "message": "no turn" } })),
        CodexRecord::TurnRefused("no turn".into())
    );

    // A resolved server request ends the approval pause it opened.
    status.pending_control_request = Some(serde_json::json!({ "id": 4, "method": "item/commandExecution/requestApproval" }));
    assert_eq!(
        track_codex_record(
            &mut status,
            &serde_json::json!({ "method": "serverRequest/resolved", "params": { "requestId": 4 } })
        ),
        CodexRecord::Resolved
    );
    assert!(status.pending_control_request.is_none());

    // A refused resume is not fatal: the surface answers it with thread/start.
    status.codex_thread_id = None;
    note_codex_request(
        &mut status,
        &serde_json::json!({ "id": 11, "method": "thread/resume", "params": {} }),
    );
    assert_eq!(
        track_codex_record(
            &mut status,
            &serde_json::json!({ "id": 11, "error": { "message": "thread not found" } })
        ),
        CodexRecord::Ours
    );
    assert!(status.codex_thread_error.is_none());
    note_codex_request(
        &mut status,
        &serde_json::json!({ "id": 12, "method": "thread/start", "params": {} }),
    );
    assert_eq!(
        track_codex_record(
            &mut status,
            &serde_json::json!({ "id": 12, "error": { "message": "refused" } })
        ),
        CodexRecord::Ours
    );
    assert_eq!(status.codex_thread_error.as_deref(), Some("refused"));
}

#[test]
fn headless_codex_refused_thread_resume_sets_thread_error_immediately() {
    let mut status = Status::default();
    note_codex_request(
        &mut status,
        &serde_json::json!({ "id": 2, "method": "thread/resume", "params": { "threadId": "stale-1" } }),
    );
    assert_eq!(
        track_codex_record_for_surface(
            &mut status,
            &serde_json::json!({ "id": 2, "error": { "message": "thread not found" } }),
            false,
        ),
        CodexRecord::Ours
    );
    assert_eq!(
        status.codex_thread_error.as_deref(),
        Some("thread not found"),
        "headless Codex resume failure must fail wait_for_codex_thread immediately instead of hanging 10s"
    );
}

#[test]
fn parse_codex_models_record_lists_visible_models_once() {
    assert!(parse_codex_models_record("{not json").is_none());
    assert!(parse_codex_models_record(r#"{"method":"model/list"}"#).is_none());
    assert!(parse_codex_models_record(r#"{"id":3,"result":{"data":[]}}"#).is_none());
    assert_eq!(
        parse_codex_models_record(r#"{"id":2,"error":{"message":"not signed in"}}"#),
        Some(Err("not signed in".into()))
    );

    let listed = parse_codex_models_record(
        r#"{"jsonrpc":"2.0","id":2,"result":{"data":[
            {"model":"gpt-5.1-codex","displayName":"GPT-5.1 Codex"},
            {"model":"gpt-5.1-codex","displayName":"duplicate"},
            {"model":"hidden-one","hidden":true},
            {"id":"fallback-id"}
        ]}}"#,
    );
    assert_eq!(
        listed,
        Some(Ok(vec![
            ChatModel {
                provider: "codex".into(),
                id: "gpt-5.1-codex".into(),
                name: "GPT-5.1 Codex".into(),
                context_window: None,
            },
            ChatModel {
                provider: "codex".into(),
                id: "fallback-id".into(),
                name: "fallback-id".into(),
                context_window: None,
            },
        ]))
    );
}

#[test]
fn parse_pi_models_and_codex_models_preserve_context_window_metadata() {
    let pi_rows = vec![
        serde_json::json!({
            "provider": "codemaker",
            "id": "gemini-4-neon",
            "name": "Gemini 4 Neon",
            "contextWindow": 1_000_000
        }),
        serde_json::json!({
            "provider": "anthropic",
            "id": "claude-sonnet-4-5",
            "context_window": 200_000.0
        }),
        serde_json::json!({"provider": "ignored", "id": "  "}),
    ];
    let parsed_pi = super::catalog::parse_pi_models(&pi_rows);
    assert_eq!(
        parsed_pi,
        vec![
            ChatModel {
                provider: "codemaker".into(),
                id: "gemini-4-neon".into(),
                name: "Gemini 4 Neon".into(),
                context_window: Some(1_000_000),
            },
            ChatModel {
                provider: "anthropic".into(),
                id: "claude-sonnet-4-5".into(),
                name: "claude-sonnet-4-5".into(),
                context_window: Some(200_000),
            },
        ]
    );

    let codex = parse_codex_models_record(
        r#"{"jsonrpc":"2.0","id":2,"result":{"data":[
            {"model":"gpt-5.4","displayName":"GPT-5.4","modelContextWindow":272000}
        ]}}"#,
    );
    assert_eq!(
        codex,
        Some(Ok(vec![ChatModel {
            provider: "codex".into(),
            id: "gpt-5.4".into(),
            name: "GPT-5.4".into(),
            context_window: Some(272_000),
        }]))
    );
}

#[test]
fn activity_line_names_the_tool_and_the_argument_that_identifies_it() {
    let command = serde_json::json!({ "command": "npm  run\ntypecheck" });
    assert_eq!(
        activity_line("Bash", Some(&command)).as_deref(),
        Some("Bash: npm run typecheck")
    );
    let path = serde_json::json!({ "file_path": "src/renderer/app.ts" });
    assert_eq!(
        activity_line("Read", Some(&path)).as_deref(),
        Some("Read: src/renderer/app.ts")
    );
    // `command` wins over `description` when a call carries both.
    let both = serde_json::json!({ "description": "run tests", "command": "npm test" });
    assert_eq!(
        activity_line("Bash", Some(&both)).as_deref(),
        Some("Bash: npm test")
    );
    // A call whose arguments say nothing useful keeps the bare tool name.
    assert_eq!(
        activity_line("TodoWrite", Some(&serde_json::json!({ "todos": [] }))).as_deref(),
        Some("TodoWrite")
    );
    assert_eq!(activity_line("  ", None), None);
}

#[test]
fn activity_lines_keep_the_head_and_flatten_whitespace() {
    let long = "x".repeat(400);
    let line = clip_head(&format!("Bash: {long}"));
    assert!(line.chars().count() <= MAX_ACTIVITY_LINE_CHARS);
    assert!(line.ends_with('…'));
    assert!(line.starts_with("Bash: xxx"));
}

#[test]
fn note_activity_caps_the_log_and_skips_blank_lines() {
    let mut log = Vec::new();
    note_activity(&mut log, Some("  ".into()));
    for i in 0..(MAX_ACTIVITY_LINES + 5) {
        note_activity(&mut log, Some(format!("tool {i}")));
    }
    assert_eq!(log.len(), MAX_ACTIVITY_LINES);
    assert_eq!(log[0], "tool 0");
}

#[test]
fn codex_activity_maps_the_tool_items_it_knows() {
    assert_eq!(
        codex_activity(Some(&serde_json::json!({
            "type": "commandExecution",
            "command": ["C:\\pwsh.exe", "-Command", "npm test"]
        })))
        .as_deref(),
        Some("Bash: C:\\pwsh.exe -Command npm test")
    );
    assert_eq!(
        codex_activity(Some(&serde_json::json!({
            "type": "fileChange",
            "changes": [{ "path": "src/app.ts" }]
        })))
        .as_deref(),
        Some("Edit: src/app.ts")
    );
    assert_eq!(
        codex_activity(Some(&serde_json::json!({
            "type": "fileChange",
            "changes": { "src/app.ts": { "type": "update" } }
        })))
        .as_deref(),
        Some("Edit: src/app.ts")
    );
    assert_eq!(
        codex_activity(Some(&serde_json::json!({ "type": "agentMessage" }))),
        None
    );
    assert_eq!(codex_activity(None), None);
}

#[test]
fn single_turn_usage_extraction_covers_pi_and_codex_with_cache() {
    struct CaptureSink(std::sync::Mutex<Vec<crate::host_spi::SingleTurnEvent>>);
    impl crate::host_spi::SingleTurnSink for CaptureSink {
        fn on_event(&self, event: crate::host_spi::SingleTurnEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    let sink = CaptureSink(std::sync::Mutex::new(Vec::new()));

    let pi_msg_end = serde_json::json!({
        "type": "message_end",
        "message": {
            "role": "assistant",
            "usage": {
                "input": 420,
                "output": 85,
                "cacheRead": 1200,
                "cacheWrite": 100,
                "cost": { "total": 0.0042 }
            }
        }
    });
    emit_worker_usage_for_single_turn(Agent::Pi, &pi_msg_end, &sink);

    let codex_usage = serde_json::json!({
        "method": "thread/tokenUsage/updated",
        "params": {
            "tokenUsage": {
                "last": {
                    "inputTokens": 2000,
                    "cachedInputTokens": 1500,
                    "cacheWriteInputTokens": 200,
                    "outputTokens": 150
                }
            }
        }
    });
    emit_worker_usage_for_single_turn(Agent::Codex, &codex_usage, &sink);

    let events = sink.0.lock().unwrap();
    assert_eq!(events.len(), 2);
    match &events[0] {
        crate::host_spi::SingleTurnEvent::Usage {
            input_tokens,
            output_tokens,
            cache_tokens,
            cost_usd,
        } => {
            assert_eq!((*input_tokens, *output_tokens, *cache_tokens), (420, 85, 1300));
            assert_eq!(*cost_usd, Some(0.0042));
        }
        other => panic!("unexpected event for Pi: {other:?}"),
    }
    match &events[1] {
        crate::host_spi::SingleTurnEvent::Usage {
            input_tokens,
            output_tokens,
            cache_tokens,
            cost_usd,
        } => {
            // Codex inputTokens includes cached + cacheWrite, so fresh input is 2000 - 1500 - 200 = 300.
            assert_eq!((*input_tokens, *output_tokens, *cache_tokens), (300, 150, 1700));
            assert_eq!(*cost_usd, None);
        }
        other => panic!("unexpected event for Codex: {other:?}"),
    }
}

#[test]
fn pi_prompt_payload_requests_follow_up_streaming_behavior() {
    let pi = super::wire::prompt_payload(Agent::Pi, "orch", "follow up", &[]);
    assert_eq!(pi["type"], "prompt");
    assert_eq!(pi["message"], "follow up");
    assert_eq!(pi["streamingBehavior"], "followUp");
    let claude = super::wire::prompt_payload(Agent::Claude, "orch", "hi", &[]);
    assert!(claude.get("streamingBehavior").is_none());
}

#[test]
fn busy_pi_prompt_rejection_keeps_active_worker_turn_running() {
    let mut status = Status::default();
    apply_observation_to_status(
        &mut status,
        observe_record(Agent::Pi, &serde_json::json!({ "type": "agent_start" })),
    );
    apply_observation_to_status(
        &mut status,
        observe_record(
            Agent::Pi,
            &serde_json::json!({
                "type": "message_end",
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "Still running." }] }
            }),
        ),
    );
    let rejected = observe_record(
        Agent::Pi,
        &serde_json::json!({
            "type": "response",
            "command": "prompt",
            "success": false,
            "error": "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
        }),
    );
    assert_eq!(rejected, RecordObservation::None);
    assert_eq!(apply_observation_to_status(&mut status, rejected), None);
    assert!(status.working);
    assert!(status.turn_active);
    assert_eq!(status.last_assistant_text, "Still running.");
    assert!(status.last_turn_error.is_none());
}

#[test]
fn active_codex_turn_refusal_does_not_end_the_running_turn() {
    let mut status = Status::default();
    apply_observation_to_status(
        &mut status,
        observe_record(
            Agent::Codex,
            &serde_json::json!({ "method": "turn/started", "params": { "threadId": "th-1" } }),
        ),
    );
    assert!(status.working && status.turn_active);
    note_codex_request(&mut status, &serde_json::json!({ "id": 11, "method": "turn/start", "params": { "threadId": "th-1" } }));
    assert_eq!(
        track_codex_record(&mut status, &serde_json::json!({ "id": 11, "error": { "message": "turn already active" } })),
        CodexRecord::Ours
    );
    assert!(status.working && status.turn_active, "active turn stays alive after a refused follow-up turn/start");
}

#[test]
fn pi_interactive_extension_ui_request_is_tracked_as_an_approval_pause() {
    for method in ["select", "confirm", "input", "editor"] {
        let record = serde_json::json!({
            "type": "extension_ui_request",
            "id": "ui-1",
            "method": method,
            "title": "Pick one",
            "options": ["A", "B"]
        });
        assert_eq!(
            observe_record(Agent::Pi, &record),
            RecordObservation::ApprovalRequested(Some(method.to_string()))
        );
    }
    let mut status = Status::default();
    let request = serde_json::json!({
        "type": "extension_ui_request",
        "id": "ui-1",
        "method": "confirm",
        "title": "Allow?"
    });
    apply_observation_to_status(&mut status, observe_record(Agent::Pi, &request));
    status.pending_control_request = Some(request);
    assert!(status.pending_control_request.is_some());
    // Notify/setStatus requests and missing ids are not blocking approvals.
    assert_eq!(
        observe_record(
            Agent::Pi,
            &serde_json::json!({ "type": "extension_ui_request", "method": "notify", "message": "hi" })
        ),
        RecordObservation::None
    );
    assert_eq!(
        observe_record(
            Agent::Pi,
            &serde_json::json!({ "type": "extension_ui_request", "method": "select", "title": "missing id" })
        ),
        RecordObservation::None
    );
    assert_eq!(
        super::observer::pi_ui_request_method(&serde_json::json!({
            "type": "extension_ui_request", "id": "ui-2", "method": "select"
        })),
        Some("select")
    );
    assert_eq!(
        super::observer::pi_ui_request_method(&serde_json::json!({
            "type": "extension_ui_request", "id": "ui-2", "method": "notify"
        })),
        None
    );
}
