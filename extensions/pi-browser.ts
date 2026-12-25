/**
 * MultiTerminals local browser bridge prompt extension (`pi-browser.ts`).
 *
 * Loaded by `chat_process.rs` via `pi_ext.rs` (never modifying `~/.pi`).
 * Injects only when the built-in Local Browser is open (`MT_BROWSER_OPEN=1`)
 * and `MT_BROWSER_CMD` is present; a closed browser costs zero prompt tax.
 */

export function buildBrowserGuidance(cmd: string, isBotSession = false): string | null {
  if (isBotSession) return null
  const trimmedCmd = cmd.trim()
  if (!trimmedCmd) return null

  return [
    '## MultiTerminals Local Browser',
    `Bridge: ${trimmedCmd}`,
    '- Control the built-in local WebView2 browser (default policy: localhost / 127.0.0.1 / [::1] only): `status`, `open <url>`, `navigate <url>`, `snapshot`, `click <selector>`, `type <selector> <text>`, `console`, `screenshot [--out <path>]`.',
    '- Write commands return `effects` with newly emitted `consoleErrors` and `httpErrors` (HTTP >= 400); inspect them after each step.',
  ].join('\n')
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export default function (pi: any): void {
  try {
    const enabled = (process.env.MT_BROWSER_OPEN ?? '').trim() === '1'
    const cmd = (process.env.MT_BROWSER_CMD ?? '').trim()
    const isBot = Boolean((process.env.MT_BOT_ID ?? '').trim())
    const guidance = enabled ? buildBrowserGuidance(cmd, isBot) : null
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
