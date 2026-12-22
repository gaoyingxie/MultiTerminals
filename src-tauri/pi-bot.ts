/**
 * MultiTerminals Bot identity & memory prompt extension (`pi-bot.ts`).
 *
 * Loaded by `chat_process.rs` with `-e <path>` (never modifying the user's
 * pi configuration). No-op for ordinary non-bot tabs: activates only when
 * both `MT_BOT_ID` and `MT_BOT_HOME` are present in the environment.
 *
 * On every `before_agent_start`, reads `SOUL.md`, `MEMORY.md`, `bot.json`
 * (linked projects / skills), local skill directories, and the recent
 * `memory/*.md` file list fresh from `MT_BOT_HOME` so edits made in the UI or
 * by the bot itself take effect on the very next turn.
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

function readOptionalFile(filePath: string): string {
  try {
    const raw = readFileSync(filePath, 'utf8').trim()
    if (!raw) return ''
    if (raw.length > MAX_FILE_CHARS) {
      return `${raw.slice(0, MAX_FILE_CHARS).trimEnd()}\n...[truncated]`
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
  const memory = readOptionalFile(join(trimmedHome, 'MEMORY.md'))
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

  const cliLines = ['### Bot CLI (`mt-bot`)']
  if (trimmedCmd) {
    cliLines.push(`Bridge: ${trimmedCmd}`)
  } else {
    cliLines.push('Bridge: `$MT_BOT_CMD`')
  }
  cliLines.push(
    '- Profile & memory: `profile`, `memory read`, `memory append --text <text|->`, `memory note --name <YYYY-MM-DD|slug> --text <text|-> [--overwrite]`',
    '- Items ledger: `item list [--status <s>]`, `item create --title <t> [--description <d|->] [--status <s>] [--priority <p>]`, `item update --id <id> [--status <s>] [--priority <p>] [--note <text|->]`, `item ask --prompt <q|-> [--title <t>] [--id <id>] [--options "A,B"]`',
    '- Automations: `automation list`, `automation create --title <t> --prompt <p|-> --kind <cron|interval|once> --expr <e>`, `automation toggle --id <id> --enabled <true|false>`, `automation delete --id <id>`',
    '- Cross-bot: `roster`, `handoff --to <bot-id|name|folder> --title <t> --message <m|-> [--kind handoff|question|status] [--priority <p>]`, `handoffs [--direction inbox|outbox|all]`',
    '- Suggestions & tools: `suggest --title <t> [--rationale <r|->] [--project <p>] [--priority <p>]`, `tools list`, `tools test --name <n>`, `tools propose --name <n> --url <u> [--reason <r|->]`',
    '- Threads: `threads [--all]`, `main reset` (archive Main & start a fresh Main thread)',
    '- Keep `MEMORY.md` concise and durable; write dated details with `memory note`. Use `item ask` when a decision from the owner is required, or `handoff` to coordinate with peer bots. Run `--help` for all flags.',
  )
  sections.push(cliLines.join('\n'))

  if ((sessionRole ?? '').trim().toLowerCase() === 'main') {
    sections.push(
      [
        '### Main Coordinator Thread Rules',
        '- You are the **Main Coordinator** for this bot. Stay responsive to the owner, triage requests, track items/memory, and dispatch execution to background Task Threads (`mt-orch`) — **never** tie up Main doing long implementation, debugging, testing, or multi-step repo work directly.',
        '- **Handle directly in Main**: Answer questions from `SOUL.md`/`MEMORY.md`/items, run quick single-step read-only checks (status, small file lookup, `mt-bot threads`, `mt-orch list`), update `MEMORY.md`/`memory/*.md`, and manage items/automations/handoffs via `mt-bot`.',
        '- **Mandatory delegation to Task Threads**: Any code edit, bug fix, investigation across a repository, build/test run, refactor, or multi-step work **must** be dispatched as a background Task Thread via `mt-orch spawn --task <prompt> --cwd <project_path> [--item <item_id>]`.',
        '- **Worktree default**: For code modifications, fixes, or builds in a git repository, pass `--worktree` by default so the Task Thread runs in an isolated git worktree without disturbing the owner\'s working tree. For read-only research or non-git tasks, omit `--worktree` and run in `--cwd <project_path>`.',
        '- **Do not poke around the repo before dispatching**: When a request clearly belongs to a Task Thread, do not run exploratory `ls`, `git log`, `grep`, or file reads in Main first — state the objective clearly in `--task` and let the worker investigate.',
        '- **Check live workers first**: Run `mt-orch list` before spawning a second worker on the same project or item; prefer `mt-orch send --to <id>` to follow up on an active Task Thread.',
        '- **Bot home is notes-only**: Never clone repos, create worktrees, or install project dependencies inside `$MT_BOT_HOME` — keep it strictly for `SOUL.md`, `MEMORY.md`, `memory/*.md`, and skills.',
        '- **Immediate handoff & turn end**: Once Task Thread(s) are spawned (and linked to work items), reply concisely in 1–2 lines stating what was started and **end your turn immediately**. Never sleep or poll waiting for workers.',
        '- **Waking on Task updates & questions**: When a Task Thread finishes or fails, Main wakes automatically — synthesize the result, update the item and `MEMORY.md` if durable, and report concisely to the owner. When a Task Thread calls `ask`, Main wakes first: answer via `mt-orch send --to <id>` if your memory already decides it, otherwise ask the owner (`ask_user_question` in chat, or `mt-bot item ask` when async) and forward the answer.',
        '- **Context hygiene**: This Main thread stays pinned and cannot be closed; when context grows large or the owner asks to start fresh, persist durable state to `MEMORY.md` and run `mt-bot main reset` (or let the owner click Reset Main).',
      ].join('\n'),
    )
  }

  return sections.join('\n\n')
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

    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    pi.on('before_agent_start', (event: any) => {
      try {
        const base = typeof event?.systemPrompt === 'string' ? event.systemPrompt : ''
        if (!base) return undefined
        const cmd = (process.env.MT_BOT_CMD ?? '').trim()
        const sessionRole = (process.env.MT_BOT_SESSION_ROLE ?? '').trim()
        const context = buildBotContext(botHome, cmd, botId, sessionRole)
        if (!context) return undefined
        return { systemPrompt: `${base}\n\n${context}` }
      } catch {
        return undefined
      }
    })
  } catch {
    // Fail-safe: never disrupt the chat session.
  }
}
