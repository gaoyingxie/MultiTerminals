/**
 * MultiTerminals orchestration prompt extension (`pi-orch.ts`).
 *
 * Loaded by `chat_process.rs` with `-e <path>` (never modifying the user's
 * pi configuration). When `MT_ORCH_ROLE` and `MT_ORCH_CMD` are set, appends
 * concise coordinator or worker instructions to pi's system prompt.
 */

export function buildGuidance(role: string, cmd: string): string | null {
  const trimmedCmd = cmd.trim()
  if (!trimmedCmd) return null

  if (role === 'coordinator') {
    return [
      '## MultiTerminals Orchestration',
      `Bridge: ${trimmedCmd}`,
      '- Core: spawn --task <text> [--model <id>] [--worktree], models, send --to <id> --message <text>, list, stop --worker <id>|--all.',
      '- Prefer over built-in Agent/subagent tools for workers, multi-model runs, parallel edits, worktrees, cross-project/trackable tasks; built-in subagents only for quick read-only lookups.',
      '- Omit `--agent` unless switching CLI; check models first; --worktree for parallel repo edits.',
      '- Max 8 active workers; auto-wake on results (no polling). - reads stdin; --help all flags (effort, timeout, send-key, DAG/gates, resume).',
    ].join('\n')
  }

  if (role === 'worker') {
    return [
      '## MultiTerminals Worker',
      `Delegated background worker (nested spawn disabled). Bridge: ${trimmedCmd}`,
      '- Stay strictly on task. If blocked: ask --question <text> [--options "A,B"].',
      '- Before ending turn always done --summary <text> [--status completed|failed] [--artifacts "a,b"].',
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
