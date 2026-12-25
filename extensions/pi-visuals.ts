/**
 * MultiTerminals chat guidance prompt extension (`pi-visuals.ts`).
 *
 * Loaded by `chat_process.rs` with `-e <path>` (never modifying the user's
 * pi configuration). With `MT_CHAT_VISUALS_DIR` in the environment it adds
 * concise inline-visual instructions; plain chats also get the clickable
 * `## Asking the Owner` rule. Bot chats skip Asking (their preamble covers it).
 */

export function buildVisualsGuidance(dir: string): string | null {
  const trimmedDir = dir.trim()
  if (!trimmedDir) return null

  return [
    '## Inline HTML Visuals',
    `Save fresh single-file .html (<=512KB) in MT_CHAT_VISUALS_DIR (\`${trimmedDir}\`); inline CSS/JS/data, approved CDNs, no fetch/XHR/WS/media, no 100vh.`,
    'Use host CSS vars (--background/--foreground/--card/--muted/--primary/--border/--font-sans/--font-mono/--chart-1..5) with fallbacks; never redefine :root.',
    'Embed: ::visual{file="report.html" title="Report"} (max 8/reply).',
  ].join('\n')
}

/**
 * The rule that keeps a chat's questions clickable. `null` for a Bot chat: its
 * preamble carries the same rule together with the bot-only `mt-bot item ask`
 * half, and saying it twice only costs tokens.
 */
export function buildAskingGuidance(
  env: Record<string, string | undefined> = process.env,
): string | null {
  if ((env.MT_BOT_ID ?? '').trim()) return null

  return [
    '## Asking the Owner',
    '- Owner decision: call `ask_user_question` (clickable option cards, concrete labels, recommended first, whole set in a single call).',
    '- Never write option lists as chat text (`a) … b) …`, `Option 1/2/3`, `Q1 = (b)`) when the tool can carry them.',
  ].join('\n')
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export default function (pi: any): void {
  try {
    const visuals = buildVisualsGuidance(process.env.MT_CHAT_VISUALS_DIR ?? '')
    if (!visuals || typeof pi?.on !== 'function') return
    const guidance = [visuals, buildAskingGuidance()]
      .filter((section): section is string => Boolean(section))
      .join('\n\n')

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
