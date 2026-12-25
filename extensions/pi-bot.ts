/**
 * MultiTerminals Bot identity & memory prompt extension (`pi-bot.ts`).
 *
 * Loaded by `chat_process.rs` with `-e <path>` (never modifying the user's
 * pi configuration). No-op for ordinary non-bot tabs: activates only when
 * both `MT_BOT_ID` and `MT_BOT_HOME` are present in the environment.
 *
 * The prompt context is snapshotted once per session (first `before_agent_start`)
 * and frozen for the rest of that session, so editing `MEMORY.md` or
 * `memory/*.md` mid-session never rewrites the prefix cache. A new session,
 * `/clear`, or session switch clears the snapshot and reads fresh state.
 *
 * # Failure policy
 *
 * Never throw out of an extension hook: missing/unreadable files, a missing
 * event field, or an older pi build without `before_agent_start` simply skip
 * the missing pieces without affecting the chat session.
 */

import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

const MAX_FILE_CHARS = 24_000
export const MAX_MEMORY_CHARS = 8_000
export const MEMORY_TRUNCATION_NOTE =
  '... [truncated: keep MEMORY.md concise and move details to memory/*.md]'
const MAX_RECENT_NOTES = 15
const MAX_LINKED_PROJECTS = 12
const MAX_SKILLS = 24
const LOCAL_SKILL_DIRS = ['skills', '.pi/skills', '.agents/skills', '.claude/skills'] as const

interface LinkedProjectSummary {
  name: string
  path: string
}

interface BotMetadataSummary {
  linkedProjects: LinkedProjectSummary[]
  declaredSkills: string[]
}

function truncateAtLine(raw: string, maxChars: number): string {
  const head = raw.slice(0, maxChars)
  const cut = head.lastIndexOf('\n')
  return (cut > 0 ? head.slice(0, cut) : head).trimEnd()
}

function readOptionalFile(filePath: string): string {
  try {
    const raw = readFileSync(filePath, 'utf8').trim()
    if (!raw) return ''
    if (raw.length > MAX_FILE_CHARS) {
      return `${truncateAtLine(raw, MAX_FILE_CHARS)}\n...[truncated]`
    }
    return raw
  } catch {
    return ''
  }
}

function readMemoryFile(filePath: string): string {
  try {
    const raw = readFileSync(filePath, 'utf8').trim()
    if (!raw) return ''
    if (raw.length > MAX_MEMORY_CHARS) {
      return `${truncateAtLine(raw, MAX_MEMORY_CHARS)}\n${MEMORY_TRUNCATION_NOTE}`
    }
    return raw
  } catch {
    return ''
  }
}

function listRecentMemoryNotes(homeDir: string): string[] {
  try {
    const entries = readdirSync(join(homeDir, 'memory'), { withFileTypes: true })
    return entries
      .filter((entry) => entry.isFile() && /\.md$/i.test(entry.name))
      .map((entry) => entry.name)
      .sort((a, b) => b.localeCompare(a))
      .slice(0, MAX_RECENT_NOTES)
  } catch {
    return []
  }
}

function readBotMetadata(homeDir: string): BotMetadataSummary {
  const linkedProjects: LinkedProjectSummary[] = []
  const declaredSkills: string[] = []
  try {
    const raw = readFileSync(join(homeDir, 'bot.json'), 'utf8')
    const parsed = JSON.parse(raw) as Record<string, unknown> | null
    if (!parsed || typeof parsed !== 'object') {
      return { linkedProjects, declaredSkills }
    }

    const rawProjects = Array.isArray(parsed.linkedProjects)
      ? parsed.linkedProjects
      : Array.isArray(parsed.linked_projects)
        ? parsed.linked_projects
        : []
    const seenProjects = new Set<string>()
    for (const item of rawProjects) {
      if (linkedProjects.length >= MAX_LINKED_PROJECTS) break
      let name = ''
      let path = ''
      if (typeof item === 'string') {
        path = item.trim()
      } else if (item && typeof item === 'object') {
        const rec = item as Record<string, unknown>
        if (typeof rec.name === 'string') name = rec.name.trim()
        if (typeof rec.path === 'string') path = rec.path.trim()
      }
      if (!name && !path) continue
      const key = `${name}\0${path}`
      if (seenProjects.has(key)) continue
      seenProjects.add(key)
      linkedProjects.push({ name, path })
    }

    const rawSkills = Array.isArray(parsed.skills) ? parsed.skills : []
    for (const item of rawSkills) {
      if (declaredSkills.length >= MAX_SKILLS) break
      let label = ''
      if (typeof item === 'string') {
        label = item.trim()
      } else if (item && typeof item === 'object') {
        const rec = item as Record<string, unknown>
        if (typeof rec.name === 'string' && rec.name.trim()) {
          label = rec.name.trim()
        } else if (typeof rec.path === 'string' && rec.path.trim()) {
          label = rec.path.trim()
        }
      }
      if (label) declaredSkills.push(label)
    }
  } catch {
    // Best-effort: missing or malformed bot.json must never break prompt assembly.
  }
  return { linkedProjects, declaredSkills }
}

function discoverSkillsInRoot(rootDir: string, out: Set<string>): void {
  if (!rootDir || out.size >= MAX_SKILLS) return
  for (const rel of LOCAL_SKILL_DIRS) {
    if (out.size >= MAX_SKILLS) break
    const dir = join(rootDir, rel)
    let entries
    try {
      entries = readdirSync(dir, { withFileTypes: true })
    } catch {
      continue
    }
    for (const entry of entries) {
      if (out.size >= MAX_SKILLS) break
      if (entry.isDirectory() && !entry.name.startsWith('.')) {
        try {
          if (existsSync(join(dir, entry.name, 'SKILL.md'))) {
            out.add(entry.name)
          }
        } catch {
          // Ignore unreadable skill folder.
        }
      } else if (
        entry.isFile() &&
        /\.md$/i.test(entry.name) &&
        !/^readme\.md$/i.test(entry.name)
      ) {
        const stem = entry.name.replace(/\.md$/i, '').trim()
        if (stem) out.add(stem)
      }
    }
  }
}

function collectSkills(
  homeDir: string,
  linkedProjects: readonly LinkedProjectSummary[],
  declaredSkills: readonly string[],
): string[] {
  const skills = new Set<string>()
  for (const s of declaredSkills) {
    if (skills.size >= MAX_SKILLS) break
    skills.add(s)
  }
  discoverSkillsInRoot(homeDir, skills)
  for (const proj of linkedProjects) {
    if (skills.size >= MAX_SKILLS) break
    if (proj.path) discoverSkillsInRoot(proj.path, skills)
  }
  return Array.from(skills).slice(0, MAX_SKILLS)
}

export function buildBotContext(
  homeDir: string,
  cmd: string,
  botId?: string,
  sessionRole?: string,
): string | null {
  const trimmedHome = homeDir.trim()
  if (!trimmedHome) return null

  const soul = readOptionalFile(join(trimmedHome, 'SOUL.md'))
  const memory = readMemoryFile(join(trimmedHome, 'MEMORY.md'))
  const recentNotes = listRecentMemoryNotes(trimmedHome)
  const { linkedProjects, declaredSkills } = readBotMetadata(trimmedHome)
  const skills = collectSkills(trimmedHome, linkedProjects, declaredSkills)
  const trimmedCmd = cmd.trim()
  const trimmedId = (botId ?? '').trim()

  const sections: string[] = ['## MultiTerminals Bot']
  const meta: string[] = []
  if (trimmedId) meta.push(`Bot ID: \`${trimmedId}\``)
  meta.push(`Home: \`${trimmedHome}\``)
  sections.push(meta.join(' | '))

  if (linkedProjects.length > 0) {
    const projectLines = linkedProjects.map((proj) => {
      if (proj.name && proj.path) return `- **${proj.name}** (\`${proj.path}\`)`
      if (proj.path) return `- \`${proj.path}\``
      return `- **${proj.name}**`
    })
    sections.push(`### Linked Projects\n${projectLines.join('\n')}`)
  }

  if (skills.length > 0) {
    const list = skills.map((name) => `\`${name}\``).join(', ')
    sections.push(`### Skills\n${list}`)
  }

  if (soul) {
    sections.push(`### Identity (SOUL.md)\n${soul}`)
  }

  if (memory) {
    sections.push(`### Long-Term Memory (MEMORY.md)\n${memory}`)
  }

  if (recentNotes.length > 0) {
    const list = recentNotes.map((name) => `\`memory/${name}\``).join(', ')
    sections.push(`### Recent Memory Notes\n${list}`)
  }

  const cliLines = [
    '### Bot CLI (`mt-bot`)',
    trimmedCmd ? `Run: ${trimmedCmd} / \`$MT_BOT_CMD\`` : 'Run: `$MT_BOT_CMD`',
    'profile; memory read|append --text <t>; memory note --name <date|slug> --text <t> [--overwrite]',
    'item list [--status <s>]; item create --title <t> [--description <d>] [--status <s>] [--priority low|normal|high|urgent]; item update --id <id> [--status <s>] [--priority <p>] [--note <t>] [--artifact <path>]; item ask --prompt <q> [--title <t>] [--id <id>] [--options <a,b,c>]',
    'automation list|create --title <t> --prompt <p> --kind cron|interval|once --expr <e> [--disabled]|toggle --id <id> --enabled <true|false>|delete --id <id>',
    'roster; handoff --to <bot|folder> --title <t> --message <m> [--kind handoff|question|status] [--priority <p>]; handoffs [--direction inbox|outbox|all]',
    'suggest --title <t> [--rationale <r>|--project <p>|--priority <p>]; tools list|test|propose',
    'threads [--all]; thread close --id <id> (not Main); main reset',
    '### Asking the Owner',
    'chat ask_user_question (clickable option cards; recommended first, one call, no prose lists); mt-bot item ask (needs_you) for blocking decisions/approvals.',
  ]
  sections.push(cliLines.join('\n'))

  if ((sessionRole ?? '').trim().toLowerCase() === 'main') {
    sections.push(
      [
        '### Main Coordinator Thread Rules',
        'Main: triage, answer SOUL/MEMORY/items, quick checks (mt-bot threads, mt-orch list), manage items/automations/handoffs; no long coding/debug/test/multi-step.',
        '- **Mandatory delegation to Task Threads**: edit/fix/research/build/test/refactor/multi-step -> mt-orch spawn --task <task> --cwd <path> [--item <id>]; --worktree for git changes/builds (not read-only).',
        '- No repo poking; mt-orch list/send --to <id>; after spawn+link reply 1-2 lines, end turn (no polling).',
        '- $MT_BOT_HOME notes/skills only; no repos/worktrees/deps.',
        '- Task done/fail: report + update item/MEMORY; ask: mt-orch send --to <id> or owner (ask_user_question / async mt-bot item ask), forward.',
        '- Pinned: save MEMORY.md; mt-bot main reset on growth/owner ask.',
      ].join('\n'),
    )
  }

  return sections.join('\n\n')
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
function sessionIdOf(event: any, ctx: any): string {
  try {
    const id = ctx?.sessionManager?.getSessionId?.()
    if (typeof id === 'string') return id.trim()
  } catch {
    // Replaced/older context: fall through to event fields.
  }
  for (const key of ['sessionId', 'session_id']) {
    const value = event?.[key]
    if (typeof value === 'string' && value.trim()) return value.trim()
  }
  return ''
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export default function (pi: any): void {
  try {
    // One-shot Bot MCP tool injection: read and IMMEDIATELY scrub from process.env
    // so descendant shells and tool subprocesses can never inherit decrypted secrets.
    const rawBotTools = process.env.MT_PI_BOT_TOOLS
    delete process.env.MT_PI_BOT_TOOLS
    if (typeof rawBotTools === 'string' && rawBotTools.trim() !== '') {
      try {
        const parsed = JSON.parse(rawBotTools)
        if (Array.isArray(parsed) && typeof pi?.registerMcpServer === 'function') {
          for (const entry of parsed) {
            if (!entry || typeof entry !== 'object' || typeof entry.name !== 'string') continue
            try {
              pi.registerMcpServer(entry)
            } catch {
              // Fail-safe per server: never abort session startup if one MCP registration fails.
            }
          }
        }
      } catch {
        // Ignore malformed payload safely after scrubbing env.
      }
    }
    const botId = (process.env.MT_BOT_ID ?? '').trim()
    const botHome = (process.env.MT_BOT_HOME ?? '').trim()
    if (!botId || !botHome || typeof pi?.on !== 'function') return

    // Cache the rendered context per session: the system prompt must stay
    // byte-identical across turns unless a new session starts.
    let snapshot: { sessionId: string; context: string } | null = null
    const resetSnapshot = () => {
      snapshot = null
    }
    pi.on('session_start', resetSnapshot)
    pi.on('session_shutdown', resetSnapshot)

    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    pi.on('before_agent_start', (event: any, ctx?: any) => {
      try {
        const base = typeof event?.systemPrompt === 'string' ? event.systemPrompt : ''
        if (!base) return undefined
        const sessionId = sessionIdOf(event, ctx)
        if (snapshot === null || snapshot.sessionId !== sessionId) {
          const cmd = (process.env.MT_BOT_CMD ?? '').trim()
          const sessionRole = (process.env.MT_BOT_SESSION_ROLE ?? '').trim()
          const context = buildBotContext(botHome, cmd, botId, sessionRole)
          if (!context) return undefined
          snapshot = { sessionId, context }
        }
        return { systemPrompt: `${base}\n\n${snapshot.context}` }
      } catch {
        return undefined
      }
    })
  } catch {
    // Fail-safe: never disrupt the chat session.
  }
}
