//! Per-bot skills: list, read, upsert, copy and mount.

use crate::*;

impl BotsService {
    fn update_disabled_skill_for_bot(&self, bot_id: &str, key: &str, enabled: bool) -> Result<BotRecord, String> {
        let now = now_ms();
        let mut inner = self.inner.lock_or_recover();
        let record = inner.bots.iter_mut().find(|b| b.id == bot_id)
            .ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let next = skills_manage::apply_skill_toggle(&record.disabled_skills, key, enabled)?;
        if next != record.disabled_skills {
            record.disabled_skills = next;
            record.updated_at = now;
            let _ = store::sync_bot_metadata(record);
            let cloned = record.clone();
            self.persist_registry_locked(&inner)?;
            Ok(cloned)
        } else {
            Ok(record.clone())
        }
    }

    #[allow(dead_code)]
    pub fn sync_bot_skills(&self, bot_id: &str) -> Result<skills_mount::SkillSyncReport, String> {
        let bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let report = skills_mount::sync_bot_skills_with_disabled(Path::new(&bot.home_path), &bot.linked_projects, &bot.disabled_skills)?;
        self.emit_changed("skills_synced");
        Ok(report)
    }

    pub fn skills_list(&self, bot_id: &str) -> Result<Vec<skills_manage::BotSkillSummary>, String> {
        self.skills_list_with_user_home(bot_id, resolve_user_home_dir().as_deref())
    }

    pub fn skills_list_with_user_home(&self, bot_id: &str, user_home: Option<&Path>) -> Result<Vec<skills_manage::BotSkillSummary>, String> {
        let bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
        Ok(skills_manage::list_skills_for_bot(&bot, user_home))
    }

    pub fn skills_read(
        &self, bot_id: &str, scope: skills_manage::BotSkillScope, slug: &str, source_path: Option<&str>,
    ) -> Result<skills_manage::BotSkillContent, String> {
        self.skills_read_with_user_home(bot_id, resolve_user_home_dir().as_deref(), scope, slug, source_path)
    }

    pub fn skills_read_with_user_home(
        &self, bot_id: &str, user_home: Option<&Path>, scope: skills_manage::BotSkillScope, slug: &str, source_path: Option<&str>,
    ) -> Result<skills_manage::BotSkillContent, String> {
        let bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
        skills_manage::read_skill_for_bot(&bot, user_home, scope, slug, source_path)
    }

    pub fn skills_upsert(&self, input: skills_manage::BotSkillUpsertInput) -> Result<skills_manage::BotSkillSummary, String> {
        let slug = input.slug.trim().to_string();
        let initial_bot = self.get_bot(&input.bot_id).ok_or_else(|| format!("bot not found: {}", input.bot_id))?;
        skills_manage::upsert_bot_skill_files(Path::new(&initial_bot.home_path), &slug, &input.markdown)?;
        let bot = match input.enabled {
            Some(en) => self.update_disabled_skill_for_bot(&input.bot_id, &skills_mount::bot_skill_key(&slug), en)?,
            None => initial_bot,
        };
        skills_mount::sync_bot_skills_with_disabled(Path::new(&bot.home_path), &bot.linked_projects, &bot.disabled_skills)?;
        self.emit_changed("bot_skill_upserted");
        skills_manage::list_skills_for_bot(&bot, None).into_iter()
            .find(|s| s.scope == skills_manage::BotSkillScope::Bot && s.slug == slug)
            .ok_or_else(|| format!("saved skill '{slug}' could not be read back"))
    }

    pub fn skills_delete(&self, bot_id: &str, slug: &str) -> Result<(), String> {
        let initial_bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
        skills_manage::delete_bot_skill_files(Path::new(&initial_bot.home_path), slug)?;
        let bot = self.update_disabled_skill_for_bot(bot_id, &skills_mount::bot_skill_key(slug), true)?;
        skills_mount::sync_bot_skills_with_disabled(Path::new(&bot.home_path), &bot.linked_projects, &bot.disabled_skills)?;
        self.emit_changed("bot_skill_deleted");
        Ok(())
    }

    pub fn skills_toggle(&self, bot_id: &str, skill_key: &str, enabled: bool) -> Result<Vec<skills_manage::BotSkillSummary>, String> {
        self.skills_toggle_with_user_home(bot_id, resolve_user_home_dir().as_deref(), skill_key, enabled)
    }

    pub fn skills_toggle_with_user_home(
        &self, bot_id: &str, user_home: Option<&Path>, skill_key: &str, enabled: bool,
    ) -> Result<Vec<skills_manage::BotSkillSummary>, String> {
        let bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
        let norm_key = skills_mount::normalize_skill_key(skill_key);
        let _ = skills_manage::apply_skill_toggle(&bot.disabled_skills, &norm_key, enabled)?;
        if !enabled && !skills_manage::list_skills_for_bot(&bot, None).into_iter().any(|s| s.toggleable && s.key == norm_key) {
            return Err(format!("toggleable skill not found on bot: {skill_key}"));
        }
        let updated = self.update_disabled_skill_for_bot(bot_id, &norm_key, enabled)?;
        skills_mount::sync_bot_skills_with_disabled(Path::new(&updated.home_path), &updated.linked_projects, &updated.disabled_skills)?;
        self.emit_changed("bot_skill_toggled");
        Ok(skills_manage::list_skills_for_bot(&updated, user_home))
    }

    pub fn skills_copy_to_bot(&self, input: skills_manage::BotSkillCopyInput) -> Result<skills_manage::BotSkillSummary, String> {
        self.skills_copy_to_bot_with_user_home(input, resolve_user_home_dir().as_deref())
    }

    pub fn skills_copy_to_bot_with_user_home(
        &self, input: skills_manage::BotSkillCopyInput, user_home: Option<&Path>,
    ) -> Result<skills_manage::BotSkillSummary, String> {
        let bot = self.get_bot(&input.bot_id).ok_or_else(|| format!("bot not found: {}", input.bot_id))?;
        let (target_slug, _) = skills_manage::copy_skill_to_bot_files(&bot, user_home, &input)?;
        skills_mount::sync_bot_skills_with_disabled(Path::new(&bot.home_path), &bot.linked_projects, &bot.disabled_skills)?;
        self.emit_changed("bot_skill_copied");
        skills_manage::list_skills_for_bot(&bot, user_home).into_iter()
            .find(|s| s.scope == skills_manage::BotSkillScope::Bot && s.slug == target_slug)
            .ok_or_else(|| format!("copied skill '{target_slug}' could not be read back"))
    }

    pub fn skills_sync(&self, bot_id: &str) -> Result<skills_manage::BotSkillSyncSummary, String> {
        Ok(skills_manage::BotSkillSyncSummary::from(self.sync_bot_skills(bot_id)?))
    }

    #[allow(dead_code)]
    pub fn mounted_skills_for_bot(&self, bot_id: &str) -> Result<Vec<skills_mount::MountedSkillEntry>, String> {
        let bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
        Ok(skills_mount::read_mounted_skills(Path::new(&bot.home_path)))
    }
}
