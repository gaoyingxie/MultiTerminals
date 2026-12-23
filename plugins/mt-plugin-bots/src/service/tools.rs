//! MCP tool servers and proposals.

use crate::*;

impl BotsService {
    pub fn tools_list(&self, bot_id: &str) -> Result<Vec<mcp_tools::BotMcpServerSummary>, String> {
        mcp_tools::summarize_bot_tools(&self.data_dir, bot_id, &self.bot_home_path(bot_id)?)
    }

    pub fn tools_upsert(&self, input: BotMcpServerUpsertInput) -> Result<mcp_tools::BotMcpServerSummary, String> {
        let home = self.bot_home_path(&input.bot_id)?;
        let name = input.name.trim().to_string();
        mcp_tools::validate_mcp_server_name(&name)?;
        let mut tools_file = mcp_tools::load_bot_tools(&home);
        let existing_idx = tools_file.servers.iter().position(|s| s.name.eq_ignore_ascii_case(&name));
        let existing = existing_idx.map(|i| tools_file.servers[i].clone());
        let replace_secrets = input.replace_secrets.unwrap_or(false);
        let remove_keys = input.remove_secret_keys.unwrap_or_default();
        let is_http = input.transport == mcp_tools::BotMcpTransport::Http;

        let sync_secret = |active: bool, default_id: String, old_id: Option<&str>, old_names: &[String], incoming: Option<&std::collections::BTreeMap<String, String>>| -> Result<(Option<String>, Vec<String>), String> {
            if active {
                upsert_tool_secret_map(ToolSecretUpsert {
                    data_dir: &self.data_dir, bot_id: &input.bot_id, default_cred_id: default_id,
                    existing_cred_id: old_id, existing_names: old_names, incoming, remove_keys: &remove_keys, replace_secrets,
                })
            } else {
                if let Some(id) = old_id { let _ = secrets_dpapi::delete_secret(&self.data_dir, &input.bot_id, id); }
                Ok((None, Vec::new()))
            }
        };
        let (credential_id, header_names) = sync_secret(
            is_http, format!("mcp_http_{name}"),
            existing.as_ref().and_then(|e| e.credential_id.as_deref()),
            existing.as_ref().map(|e| e.header_names.as_slice()).unwrap_or(&[]),
            input.headers.as_ref(),
        )?;
        let (env_credential_id, env_names) = sync_secret(
            !is_http, format!("mcp_env_{name}"),
            existing.as_ref().and_then(|e| e.env_credential_id.as_deref()),
            existing.as_ref().map(|e| e.env_names.as_slice()).unwrap_or(&[]),
            input.env.as_ref(),
        )?;

        let cfg = mcp_tools::BotMcpServerConfig {
            name: name.clone(), transport: input.transport,
            url: is_http.then(|| clean_opt(input.url).or_else(|| existing.as_ref().and_then(|e| e.url.clone()))).flatten(),
            credential_id,
            command: (!is_http).then(|| clean_opt(input.command).or_else(|| existing.as_ref().and_then(|e| e.command.clone()))).flatten(),
            args: if !is_http { input.args.or_else(|| existing.as_ref().map(|e| e.args.clone())).unwrap_or_default() } else { Vec::new() },
            env_credential_id,
            enabled: input.enabled.or_else(|| existing.as_ref().map(|e| e.enabled)).unwrap_or(true),
            header_names, env_names,
            extra: existing.map(|e| e.extra).unwrap_or_default(),
        };
        mcp_tools::validate_mcp_server_config(&cfg)?;
        if let Some(idx) = existing_idx { tools_file.servers[idx] = cfg.clone(); } else { tools_file.servers.push(cfg.clone()); }
        mcp_tools::save_bot_tools(&home, &tools_file)?;
        self.emit_changed("bot_tools_updated");
        Ok(mcp_tools::summarize_server(&cfg, &cfg.header_names, &cfg.env_names))
    }

    pub fn tools_delete(&self, bot_id: &str, name: &str) -> Result<(), String> {
        let home = self.bot_home_path(bot_id)?;
        let mut tools_file = mcp_tools::load_bot_tools(&home);
        let idx = tools_file.servers.iter().position(|s| s.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("MCP tool not found on bot {bot_id}: {name}"))?;
        let removed = tools_file.servers.remove(idx);
        for cid in removed.credential_id.iter().chain(removed.env_credential_id.iter()) {
            let _ = secrets_dpapi::delete_secret(&self.data_dir, bot_id, cid);
        }
        mcp_tools::save_bot_tools(&home, &tools_file)?;
        self.emit_changed("bot_tools_updated");
        Ok(())
    }

    pub fn tools_test(&self, bot_id: &str, name: &str) -> Result<mcp_tools::McpConnectivityResult, String> {
        let tools_file = mcp_tools::load_bot_tools(&self.bot_home_path(bot_id)?);
        let server = tools_file.servers.iter().find(|s| s.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("MCP tool not found on bot {bot_id}: {name}"))?;
        let headers = (server.transport == mcp_tools::BotMcpTransport::Http)
            .then(|| server.credential_id.as_deref().and_then(|c| secrets_dpapi::read_secret_map(&self.data_dir, bot_id, c).ok().flatten()))
            .flatten();
        Ok(mcp_tools::test_mcp_server_connectivity(server, headers.as_ref()))
    }

    pub fn propose_tool(
        &self, bot_id: &str, name: &str, url: &str, reason: Option<&str>, session_id: Option<String>,
    ) -> Result<BotItem, String> {
        let (trimmed_name, trimmed_url) = (name.trim(), url.trim());
        mcp_tools::validate_mcp_server_name(trimmed_name)?;
        mcp_tools::validate_http_url(trimmed_url)?;
        let mut summary = format!("Proposed MCP server `{trimmed_name}`\nURL: {trimmed_url}");
        if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) { summary.push_str(&format!("\nReason: {r}")); }
        self.create_item(BotItemCreateInput {
            bot_id: bot_id.into(), session_id, title: format!("Add MCP tool: {trimmed_name}"),
            description: Some(summary), status: Some(BotItemStatus::NeedsYou), priority: Some(BotItemPriority::Normal),
            question: Some(BotItemQuestion {
                prompt: format!("Approve configuring MCP server `{trimmed_name}` ({trimmed_url}) in this bot's Tools?"),
                options: vec!["Approve in Bot Tools".into(), "Decline".into()],
            }),
            artifacts: None, kind: Some(BotItemKind::Suggestion), attachments: None,
        })
    }
}
