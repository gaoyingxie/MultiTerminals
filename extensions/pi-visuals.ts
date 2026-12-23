/**
 * MultiTerminals chat guidance prompt extension (`pi-visuals.ts`).
 *
 * Loaded by `chat_process.rs` with `-e <path>` (never modifying the user's
 * pi configuration). This is the one channel that reaches *every* pi chat, so it
 * carries the app's two pieces of standing guidance:
 *
 * - With `MT_CHAT_VISUALS_DIR` in its environment, concise instructions for
 *   authoring and embedding interactive single-file HTML visuals.
 * - Unless the chat belongs to a Bot (`MT_BOT_ID`, whose preamble already says
 *   it), the `## Asking the Owner` rule: a choice goes into the
 *   `ask_user_question` cards instead of a prose `Q1 = (a) …` list. The owner
 *   asked for that on 2026-12-09 after reading exactly such a list in a chat.
 *
 * Both ride one `before_agent_start` hook. Claude and Codex get the same words
 * through `chat_visuals::agent_system_prompt` / `agent_guidance`.
 *
 * # Failure policy
 *
 * Never throw out of an extension hook: a missing event field or an older pi
 * build without `before_agent_start` simply skips injection without affecting
 * the chat session.
 */

export function buildVisualsGuidance(dir: string): string | null {
  const trimmedDir = dir.trim()
  if (!trimmedDir) return null

  return [
    '## Inline HTML Visuals',
    `- Save complete single-file \`.html\` (<= 512 KB) directly in \`MT_CHAT_VISUALS_DIR\` (\`${trimmedDir}\`; PowerShell \`$env:MT_CHAT_VISUALS_DIR\`). Use a new filename each time (letters, digits, \`.\`, \`_\`, \`-\`, ending in \`.html\`, e.g. \`latency-by-region-7c1e.html\`).`,
    '- Inline styles, scripts, and data. Prefer lightweight inline SVG/CSS; libraries/fonts only from `cdn.jsdelivr.net`, `unpkg.com`, `cdnjs.cloudflare.com`, `esm.sh`, `fonts.googleapis.com`, `fonts.gstatic.com`. No `fetch`/XHR/WS, no `<audio>`/`<video>`.',
    '- Never size to `100vh`; the frame auto-fits content height.',
    '- Use host theme tokens (`--background`, `--foreground`, `--card`, `--card-foreground`, `--muted`, `--muted-foreground`, `--primary`, `--primary-foreground`, `--accent`, `--accent-foreground`, `--border`, `--radius`, `--font-sans`, `--font-mono`, `--chart-1`..`--chart-5`) with browser-readable fallbacks; never redefine on `:root`.',
    '- Embed on its own line outside code blocks: `::visual{file="latency-by-region-7c1e.html" title="Latency by region"}` (bare `file`, optional `title`, max 8/reply).',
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
    '- A decision only the owner can make: call the `ask_user_question` tool when your tool list has it. It renders clickable option cards, so the owner answers with one click instead of retyping your text.',
    '- One question per entry, concrete option labels, the option you recommend first; put the whole set in a single call.',
    '- Never write option lists as chat text (`a) … b) …`, `Option 1/2/3`, `Q1 = (b)`) when the tool can carry them — prose choices make the owner type the answer back.',
  ].join('\n')
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export default function (pi: any): void {
  try {
    // `MT_CHAT_VISUALS_DIR` is the app's marker for "this is one of our chats", so
    // both sections ride the same gate and a chat without it stays untouched.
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
