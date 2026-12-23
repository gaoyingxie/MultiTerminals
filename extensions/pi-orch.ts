/**
 * MultiTerminals orchestration prompt extension (`pi-orch.ts`).
 *
 * Loaded by `chat_process.rs` with `-e <path>` (never modifying the user's
 * pi configuration). When the app starts a chat or worker session with
 * `MT_ORCH_ROLE` and `MT_ORCH_CMD` in its environment, this extension appends
 * concise coordinator or worker instructions to pi's system prompt via
 * `before_agent_start`.
 *
 * # Failure policy
 *
 * Never throw out of an extension hook: a missing event field or an older pi
 * build without `before_agent_start` simply skips injection without affecting
 * the chat session.
 */

export function buildGuidance(role: string, cmd: string): string | null {
  const trimmedCmd = cmd.trim()
  if (!trimmedCmd) return null

  if (role === 'coordinator') {
    return [
      '## MultiTerminals Orchestration',
      `Bridge: ${trimmedCmd}`,
      '- Core: `spawn --task <text|-> [--model <id>] [--worktree]`, `models`, `send --to <id> --message <text|->`, `list`, `stop --worker <id>|--all`.',
      '- Prefer this bridge over built-in subagent/Agent tools for workers, multi-agent runs, specific models/CLIs, parallel edits, worktrees, cross-project or trackable tasks; use built-in subagents only for quick read-only lookups.',
      '- Omit `--agent` unless asked to switch CLI (inherits current session); check `models` first (`--model <provider>/<id>` works for pi). Use `--worktree` for parallel edits in one repo.',
      '- Max 8 active workers; results auto-wake this session (do not poll). Run `--help` for full flags (effort, timeout, send-key, DAG/gates, resume).',
    ].join('\n')
  }

  if (role === 'worker') {
    return [
      '## MultiTerminals Worker',
      `Delegated background worker (nested spawn disabled). Bridge: ${trimmedCmd}`,
      '- Stay strictly on task. If blocked: `ask --question <text|-> [--options "A,B"]`.',
      '- Before ending your turn, always report via `done --summary <text|-> [--status completed|failed] [--artifacts "a,b"]`.',
    ].join('\n')
  }

  return null
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export default function (pi: any): void {
  try {
    const role = (process.env.MT_ORCH_ROLE ?? '').trim()
    const cmd = (process.env.MT_ORCH_CMD ?? '').trim()
    const guidance = buildGuidance(role, cmd)
    if (!guidance || typeof pi?.on !== 'function') return

    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    pi.on('before_agent_start', (event: any) => {
      try {
        const base = typeof event?.systemPrompt === 'string' ? event.systemPrompt : ''
        if (!base) return undefined
        return { systemPrompt: `${base}\n\n${guidance}` }
      } catch {
        return undefined
      }
    })
  } catch {
    // Fail-safe: never disrupt the chat session.
  }
}
