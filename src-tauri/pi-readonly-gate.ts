/**
 * MultiTerminals Bot forced execution-policy gate extension for pi (`pi-readonly-gate.ts`).
 *
 * Loaded by `chat_process.rs` with `-e <path>` when spawning restricted bot runs
 * (`Look around` or `Tidy up`). Reads `MT_BOT_EXEC_POLICY` (`read_only` | `memory_only`)
 * and `MT_BOT_HOME` from the process environment and intercepts every `tool_call` event.
 *
 * # Security invariant (fail-closed)
 *
 * Mirrors `src-tauri/src/bots/read_only_policy.rs`:
 * - `read_only`: allows `read`/`grep`/`find`/`ls`; validates `bash`/`powershell`
 *   commands against the strict read-only whitelist; blocks `write`/`edit` and all
 *   unapproved tools or commands.
 * - `memory_only`: blocks all shell execution; allows `read`/`write`/`edit` strictly
 *   for `<MT_BOT_HOME>/MEMORY.md` and direct `<MT_BOT_HOME>/memory/*.md` notes.
 * - Any parse error, unknown non-empty policy, or unexpected exception inside the hook
 *   fails closed by blocking the tool call.
 */

import { existsSync, realpathSync } from 'node:fs'
import { isAbsolute, join, dirname } from 'node:path'

export type ExecutionPolicy = 'full' | 'read_only' | 'memory_only'

export type ToolCallGateDecision =
  | { allow: true }
  | { allow: false; reason: string }

export const LOOK_AROUND_REFUSAL =
  'Blocked by read-only policy (Look around): this session may only inspect repositories ' +
  'and submit suggestions. Modifying files, running write/arbitrary shell commands, or ' +
  'calling orchestration APIs is not allowed.'

export const MEMORY_ONLY_REFUSAL =
  'Blocked by memory-only policy (Tidy up): this session may only read and update its own ' +
  'MEMORY.md and memory/*.md notes. Shell commands, external files, and orchestration APIs ' +
  'are not allowed.'

const UNKNOWN_POLICY_REFUSAL =
  'Blocked by execution policy gate: unrecognized MT_BOT_EXEC_POLICY value (fail-closed).'

const MAX_UNWRAP_DEPTH = 2

const RESERVED_WINDOWS_NAMES = new Set([
  'con', 'prn', 'aux', 'nul',
  'com1', 'com2', 'com3', 'com4', 'com5', 'com6', 'com7', 'com8', 'com9',
  'lpt1', 'lpt2', 'lpt3', 'lpt4', 'lpt5', 'lpt6', 'lpt7', 'lpt8', 'lpt9',
])

const READ_ONLY_SAFE_TOOLS = new Set(['read', 'grep', 'find', 'ls'])
const MEMORY_ONLY_FILE_TOOLS = new Set(['read', 'write', 'edit'])
const SHELL_TOOLS = new Set(['bash', 'powershell'])

const SIMPLE_READ_ONLY_COMMANDS = new Set([
  'findstr', 'where', 'which', 'ls', 'dir', 'cat', 'head', 'wc',
])

const GIT_READ_ONLY_BRANCH_FLAGS = new Set([
  '-a', '-r', '--all', '--remotes', '-v', '-vv', '--verbose', '--show-current',
])

const GIT_WORKTREE_LIST_FLAGS = new Set(['--porcelain', '-v', '--verbose', '-z'])

type QuoteKind = 'none' | 'single' | 'double'

interface LexToken {
  value: string
  wholeQuote: QuoteKind
  hadQuotes: boolean
}

type UnwrapOutcome =
  | { kind: 'inner_command'; command: string }
  | { kind: 'inner_tokens'; tokens: LexToken[] }
  | { kind: 'rejected' }

export function parseExecutionPolicy(raw: string | undefined): ExecutionPolicy | null {
  const normalized = (raw ?? '').trim().toLowerCase()
  if (!normalized) return null
  if (normalized === 'full') return 'full'
  if (normalized === 'read_only') return 'read_only'
  if (normalized === 'memory_only') return 'memory_only'
  return null
}

// ============================================================================
// Fail-closed read-only shell command validator
// ============================================================================

export function commandAllowed(command: string): boolean {
  return commandAllowedDepth(command, 0)
}

function commandAllowedDepth(command: string, depth: number): boolean {
  if (depth > MAX_UNWRAP_DEPTH) return false
  const trimmed = command.trim()
  if (!trimmed) return false
  if (hasForbiddenControlChars(trimmed)) return false

  const tokens = lexCommand(trimmed)
  if (!tokens || tokens.length === 0) return false

  const unwrapped = tryUnwrapShellWrapper(tokens)
  if (unwrapped !== null) {
    if (depth >= MAX_UNWRAP_DEPTH) return false
    if (unwrapped.kind === 'rejected') return false
    if (unwrapped.kind === 'inner_command') {
      return commandAllowedDepth(unwrapped.command, depth + 1)
    }
    if (unwrapped.tokens.length === 0) return false
    if (isShellWrapperProgram(unwrapped.tokens[0])) return false
    return validateFinalTokens(unwrapped.tokens)
  }

  if (hasAnyShellMetacharOrExpansion(trimmed)) return false
  return validateFinalTokens(tokens)
}

function hasForbiddenControlChars(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const code = s.charCodeAt(i)
    if (code === 0 || code === 10 || code === 13 || (code < 0x20 && code !== 9) || code === 0x7f) {
      return true
    }
  }
  return false
}

function hasAnyShellMetacharOrExpansion(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const ch = s[i]
    if (ch === '|' || ch === '&' || ch === ';' || ch === '>' || ch === '<' || ch === '`') {
      return true
    }
    if (ch === '$' && i + 1 < s.length) {
      const next = s[i + 1]
      if (/[({a-zA-Z0-9_@*?#!\-$]/.test(next)) {
        return true
      }
    }
  }
  return containsWindowsEnvExpansion(s)
}

function containsWindowsEnvExpansion(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const ch = s[i]
    if (ch === '%') {
      let j = i + 1
      while (j < s.length && s[j] !== '%' && !/\s/.test(s[j])) {
        j++
      }
      if (j > i + 1 && j < s.length && s[j] === '%') {
        return true
      }
    } else if (ch === '!') {
      const start = i + 1
      if (start < s.length && /[A-Za-z_]/.test(s[start])) {
        let j = start + 1
        while (j < s.length && /[A-Za-z0-9_]/.test(s[j])) {
          j++
        }
        if (j < s.length && s[j] === '!') {
          return true
        }
      }
    }
  }
  return false
}

function lexCommand(input: string): LexToken[] | null {
  const len = input.length
  let i = 0
  const tokens: LexToken[] = []

  while (i < len) {
    while (i < len && (input[i] === ' ' || input[i] === '\t')) i++
    if (i >= len) break

    // Leading unquoted `#` starts a POSIX shell comment.
    if (input[i] === '#') return null

    let buf = ''
    let hadQuotes = false
    let quoteSegments = 0
    let unquotedChars = 0
    let onlyQuoteKind: QuoteKind = 'none'

    while (i < len && input[i] !== ' ' && input[i] !== '\t') {
      const c = input[i]
      if (c === '\'') {
        hadQuotes = true
        quoteSegments++
        onlyQuoteKind = 'single'
        i++
        while (i < len && input[i] !== '\'') {
          buf += input[i]
          i++
        }
        if (i >= len) return null // unclosed single quote
        i++ // consume closing `'`
      } else if (c === '"') {
        hadQuotes = true
        quoteSegments++
        onlyQuoteKind = 'double'
        i++
        while (i < len && input[i] !== '"') {
          // Reject `\"` to avoid POSIX vs Windows cmd.exe parser differentials.
          if (input[i] === '\\' && i + 1 < len && input[i + 1] === '"') {
            return null
          }
          buf += input[i]
          i++
        }
        if (i >= len) return null // unclosed double quote
        i++ // consume closing `"`
      } else if ('|&;><(){}`$^*?[]'.includes(c)) {
        return null
      } else if (c === '~' && (buf.length === 0 || buf.endsWith('='))) {
        return null
      } else {
        unquotedChars++
        buf += c
        i++
      }
    }

    if (!hadQuotes && containsWindowsEnvExpansion(buf)) {
      return null
    }

    const wholeQuote: QuoteKind =
      quoteSegments === 1 && unquotedChars === 0 ? onlyQuoteKind : 'none'

    tokens.push({ value: buf, wholeQuote, hadQuotes })
  }

  return tokens
}

function isBareProgramToken(tok: LexToken): boolean {
  if (tok.hadQuotes || !tok.value) return false
  return (
    !tok.value.includes('/') &&
    !tok.value.includes('\\') &&
    !tok.value.includes(':') &&
    !tok.value.includes('=')
  )
}

function bareProgramStem(raw: string): string | null {
  const lower = raw.toLowerCase()
  if (lower.endsWith('.exe')) {
    const stem = lower.slice(0, -4)
    if (!stem || stem.includes('.')) return null
    return stem
  }
  if (lower.includes('.')) return null
  return lower
}

function isShellWrapperProgram(tok: LexToken): boolean {
  if (!isBareProgramToken(tok)) return false
  const stem = bareProgramStem(tok.value)
  return (
    stem === 'bash' ||
    stem === 'sh' ||
    stem === 'cmd' ||
    stem === 'powershell' ||
    stem === 'pwsh'
  )
}

function tryUnwrapShellWrapper(tokens: LexToken[]): UnwrapOutcome | null {
  const first = tokens[0]
  if (!first || !isBareProgramToken(first)) return null
  const stem = bareProgramStem(first.value)
  if (!stem) return null
  const rest = tokens.slice(1)
  if (stem === 'bash' || stem === 'sh') return unwrapPosixShell(rest)
  if (stem === 'cmd') return unwrapCmdShell(rest)
  if (stem === 'powershell' || stem === 'pwsh') return unwrapPowerShell(rest)
  return null
}

function unwrapPosixShell(args: LexToken[]): UnwrapOutcome {
  let i = 0
  let sawC = false
  while (i < args.length) {
    const arg = args[i]
    if (arg.hadQuotes) break
    if (arg.value === '-c' || arg.value === '-lc' || arg.value === '-cl') {
      sawC = true
      i++
      break
    }
    if (arg.value === '-l') {
      i++
      continue
    }
    if (arg.value.startsWith('-')) return { kind: 'rejected' }
    break
  }

  if (!sawC) return { kind: 'rejected' }
  const rest = args.slice(i)
  if (rest.length !== 1) return { kind: 'rejected' }
  return { kind: 'inner_command', command: rest[0].value }
}

function unwrapCmdShell(args: LexToken[]): UnwrapOutcome {
  let i = 0
  let sawC = false
  while (i < args.length) {
    const arg = args[i]
    if (arg.hadQuotes) break
    const lower = arg.value.toLowerCase()
    if (lower === '/c') {
      sawC = true
      i++
      break
    }
    if (lower === '/d' || lower === '/s' || lower === '/q') {
      i++
      continue
    }
    if (lower.startsWith('/') || lower.startsWith('-')) return { kind: 'rejected' }
    break
  }

  if (!sawC) return { kind: 'rejected' }
  const rest = args.slice(i)
  if (rest.length === 0) return { kind: 'rejected' }
  if (rest.length === 1) {
    // cmd.exe does not treat single quotes as delimiters.
    if (rest[0].wholeQuote === 'single') return { kind: 'rejected' }
    return { kind: 'inner_command', command: rest[0].value }
  }
  for (const tok of rest) {
    if (tok.wholeQuote === 'single' || hasAnyShellMetacharOrExpansion(tok.value)) {
      return { kind: 'rejected' }
    }
  }
  return { kind: 'inner_tokens', tokens: rest }
}

function unwrapPowerShell(args: LexToken[]): UnwrapOutcome {
  let i = 0
  let sawCommand = false
  while (i < args.length) {
    const arg = args[i]
    if (arg.hadQuotes) break
    const lower = arg.value.toLowerCase()
    const normalized = lower.startsWith('/') ? lower.slice(1) : lower
    if (
      normalized === '-noprofile' ||
      normalized === 'noprofile' ||
      normalized === '-nop' ||
      normalized === 'nop' ||
      normalized === '-noninteractive' ||
      normalized === 'noninteractive' ||
      normalized === '-noni' ||
      normalized === 'noni' ||
      normalized === '-nologo' ||
      normalized === 'nologo' ||
      normalized === '-nol' ||
      normalized === 'nol'
    ) {
      i++
      continue
    }
    if (
      normalized === '-command' ||
      normalized === 'command' ||
      normalized === '-c' ||
      normalized === 'c'
    ) {
      sawCommand = true
      i++
      break
    }
    if (normalized.startsWith('-') || lower.startsWith('/')) {
      return { kind: 'rejected' }
    }
    break
  }

  if (!sawCommand) return { kind: 'rejected' }
  const rest = args.slice(i)
  if (rest.length === 0) return { kind: 'rejected' }
  if (rest.length === 1) {
    return { kind: 'inner_command', command: rest[0].value }
  }
  for (const tok of rest) {
    if (hasAnyShellMetacharOrExpansion(tok.value)) return { kind: 'rejected' }
  }
  return { kind: 'inner_tokens', tokens: rest }
}

function validateFinalTokens(tokens: LexToken[]): boolean {
  const programTok = tokens[0]
  if (!programTok || !isBareProgramToken(programTok)) return false
  const program = bareProgramStem(programTok.value)
  if (!program) return false

  const args = tokens.slice(1).map((t) => t.value)
  for (const arg of args) {
    if (hasForbiddenControlChars(arg) || hasAnyShellMetacharOrExpansion(arg)) {
      return false
    }
  }

  if (program === 'git') return validateGit(args)
  if (program === 'gh') return validateGh(args)
  if (program === 'rg') return validateRg(args)
  if (program === 'fd') return validateFd(args)
  if (program === 'tail') return validateTail(args)
  if (program === 'tree') return validateTree(args)
  return SIMPLE_READ_ONLY_COMMANDS.has(program)
}

function validateGit(args: string[]): boolean {
  let i = 0
  while (i < args.length) {
    const arg = args[i]
    if (arg === '--no-pager' || arg === '--no-optional-locks') {
      i++
      continue
    }
    if (arg === '-C') {
      const dir = args[i + 1]
      if (!dir || dir.startsWith('-')) return false
      i += 2
      continue
    }
    if (arg.startsWith('-')) return false
    break
  }

  const subcommand = args[i]
  if (!subcommand) return false
  const rest = args.slice(i + 1)

  for (const arg of rest) {
    if (arg.startsWith(':')) return false
    const lower = arg.toLowerCase()
    if (
      lower === '-c' ||
      lower.startsWith('-c=') ||
      lower === '--config' ||
      lower.startsWith('--config=') ||
      lower === '--output' ||
      lower.startsWith('--output=') ||
      lower === '--ext-diff' ||
      lower === '--textconv' ||
      lower === '--exec' ||
      lower.startsWith('--exec=') ||
      lower === '--pathspec-from-file' ||
      lower.startsWith('--pathspec-from-file=')
    ) {
      return false
    }
  }

  if (
    subcommand === 'status' ||
    subcommand === 'log' ||
    subcommand === 'show' ||
    subcommand === 'rev-parse' ||
    subcommand === 'ls-files'
  ) {
    return true
  }
  if (subcommand === 'diff') {
    return !rest.some((a) => a.toLowerCase() === '--no-index')
  }
  if (subcommand === 'branch') {
    return rest.every((a) => GIT_READ_ONLY_BRANCH_FLAGS.has(a))
  }
  if (subcommand === 'worktree') {
    if (rest[0] !== 'list') return false
    return rest.slice(1).every((a) => GIT_WORKTREE_LIST_FLAGS.has(a))
  }
  return false
}

function validateGh(args: string[]): boolean {
  if (args.length < 2) return false
  const [group, action] = args
  const allowedPair =
    (group === 'pr' &&
      (action === 'view' || action === 'list' || action === 'checks' || action === 'diff')) ||
    (group === 'issue' && (action === 'view' || action === 'list')) ||
    (group === 'run' && (action === 'view' || action === 'list'))
  if (!allowedPair) return false

  const rest = args.slice(2)
  for (let i = 0; i < rest.length; i++) {
    const arg = rest[i]
    const lower = arg.toLowerCase()

    if (
      lower === '-x' ||
      arg === '-X' ||
      lower === '--method' ||
      lower.startsWith('--method=') ||
      lower === '-f' ||
      arg === '-F' ||
      lower === '--field' ||
      lower.startsWith('--field=') ||
      lower === '--raw-field' ||
      lower.startsWith('--raw-field=') ||
      lower === '--input' ||
      lower.startsWith('--input=') ||
      lower === '-w' ||
      lower === '--web' ||
      lower === '--watch'
    ) {
      return false
    }

    if (arg.startsWith('-') && !arg.startsWith('--') && arg.length > 2) {
      if (/[XfFw]/.test(arg.slice(1))) return false
    }

    if (lower === '--hostname') {
      const host = rest[i + 1]
      if (!host || host.toLowerCase() !== 'github.com') return false
      i++
      continue
    }
    if (lower.startsWith('--hostname=')) {
      if (lower.slice('--hostname='.length) !== 'github.com') return false
      continue
    }

    if (arg === '-R' || lower === '--repo') {
      const repo = rest[i + 1]
      if (!repo || !ghRepoRefIsGithubCom(repo)) return false
      i++
      continue
    }
    if (lower.startsWith('--repo=')) {
      if (!ghRepoRefIsGithubCom(lower.slice('--repo='.length))) return false
      continue
    }
  }
  return true
}

function ghRepoRefIsGithubCom(repo: string): boolean {
  const trimmed = repo.trim().toLowerCase()
  if (!trimmed) return false
  if (trimmed.startsWith('https://')) {
    return trimmed.slice('https://'.length).startsWith('github.com/')
  }
  if (trimmed.includes('://')) return false
  const parts = trimmed.split('/').filter(Boolean)
  if (parts.length === 2) return true
  if (parts.length === 3) return parts[0] === 'github.com'
  return false
}

function validateRg(args: string[]): boolean {
  for (const arg of args) {
    const lower = arg.toLowerCase()
    if (
      lower === '--pre' ||
      lower.startsWith('--pre=') ||
      lower === '--pre-glob' ||
      lower.startsWith('--pre-glob=') ||
      lower === '--hostname-bin' ||
      lower.startsWith('--hostname-bin=')
    ) {
      return false
    }
  }
  return true
}

function validateFd(args: string[]): boolean {
  for (const arg of args) {
    const lower = arg.toLowerCase()
    if (
      arg === '-x' ||
      arg === '-X' ||
      lower === '--exec' ||
      lower.startsWith('--exec=') ||
      lower === '--exec-batch' ||
      lower.startsWith('--exec-batch=') ||
      lower === '--batch-size' ||
      lower.startsWith('--batch-size=')
    ) {
      return false
    }
    if (arg.startsWith('-') && !arg.startsWith('--') && arg.length > 2) {
      if (/[xX]/.test(arg.slice(1))) return false
    }
  }
  return true
}

function validateTail(args: string[]): boolean {
  for (const arg of args) {
    const lower = arg.toLowerCase()
    if (
      arg === '-f' ||
      arg === '-F' ||
      lower === '--follow' ||
      lower.startsWith('--follow=')
    ) {
      return false
    }
    if (arg.startsWith('-') && !arg.startsWith('--') && arg.length > 2) {
      if (/[fF]/.test(arg.slice(1))) return false
    }
  }
  return true
}

function validateTree(args: string[]): boolean {
  for (const arg of args) {
    const lower = arg.toLowerCase()
    if (
      lower === '-o' ||
      lower.startsWith('-o=') ||
      lower === '--output' ||
      lower.startsWith('--output=')
    ) {
      return false
    }
    if (arg.startsWith('-') && !arg.startsWith('--') && arg.length > 2) {
      if (arg.slice(1).includes('o')) return false
    }
  }
  return true
}

// ============================================================================
// MemoryOnly path boundary validator
// ============================================================================

export function memoryPathAllowed(botHome: string, candidatePath: string): boolean {
  const homeStr = botHome.trim()
  if (!homeStr || !candidatePath.trim()) return false
  const candStr = candidatePath
  if (homeStr.includes('\0') || candStr.includes('\0')) return false

  // Reject any explicit `..` segment outright to prevent bounce-out traversal.
  if (candStr.split(/[/\\]/).some((seg) => seg === '..')) return false

  const parsedHome = splitAndNormalizePath(homeStr)
  if (!parsedHome) return false
  if (parsedHome.parts.length === 0 && !parsedHome.root) return false

  const parsedCand = isAbsoluteCrossPlatform(candStr)
    ? splitAndNormalizePath(candStr)
    : splitAndNormalizePath(`${homeStr.replace(/[/\\]+$/, '')}/${candStr}`)
  if (!parsedCand) return false

  if (parsedHome.root.toLowerCase() !== parsedCand.root.toLowerCase()) return false
  if (parsedCand.parts.length <= parsedHome.parts.length) return false

  for (let i = 0; i < parsedHome.parts.length; i++) {
    if (parsedHome.parts[i].toLowerCase() !== parsedCand.parts[i].toLowerCase()) {
      return false
    }
  }

  const rel = parsedCand.parts.slice(parsedHome.parts.length)
  let lexicallyAllowed = false
  if (rel.length === 1) {
    lexicallyAllowed = hasSafeFilenameChars(rel[0]) && rel[0].toLowerCase() === 'memory.md'
  } else if (rel.length === 2) {
    lexicallyAllowed = rel[0].toLowerCase() === 'memory' && isValidMemoryNoteName(rel[1])
  }
  if (!lexicallyAllowed) return false

  // If botHome exists on disk, also verify via realpathSync that neither the target nor
  // its parent directory escapes botHome via a symlink or NTFS junction.
  try {
    if (existsSync(homeStr)) {
      const realHome = realpathSync(homeStr)
      const resolvedFsPath = isAbsolute(candStr) ? candStr : join(homeStr, candStr)
      if (!verifyRealpathContainment(realHome, resolvedFsPath)) {
        return false
      }
    }
  } catch {
    return false
  }

  return true
}

function verifyRealpathContainment(realHome: string, target: string): boolean {
  let checkPath: string | null = null
  if (existsSync(target)) {
    checkPath = realpathSync(target)
  } else {
    const parent = dirname(target)
    if (existsSync(parent)) {
      checkPath = realpathSync(parent)
    } else {
      return true
    }
  }

  const hp = splitAndNormalizePath(realHome)
  const cp = splitAndNormalizePath(checkPath)
  if (!hp || !cp) return false
  if (hp.root.toLowerCase() !== cp.root.toLowerCase()) return false
  if (cp.parts.length < hp.parts.length) return false
  for (let i = 0; i < hp.parts.length; i++) {
    if (hp.parts[i].toLowerCase() !== cp.parts[i].toLowerCase()) return false
  }
  return true
}

function isValidMemoryNoteName(name: string): boolean {
  if (!hasSafeFilenameChars(name)) return false
  const lower = name.toLowerCase()
  if (!lower.endsWith('.md')) return false
  const stem = lower.slice(0, -3)
  if (!stem || stem.startsWith('.')) return false
  const baseStem = stem.split('.')[0] ?? ''
  if (RESERVED_WINDOWS_NAMES.has(baseStem)) return false
  return true
}

function hasSafeFilenameChars(name: string): boolean {
  if (!name || name === '.' || name === '..') return false
  if (name.endsWith('.') || name.endsWith(' ')) return false
  for (let i = 0; i < name.length; i++) {
    const ch = name[i]
    const code = name.charCodeAt(i)
    if (':/\\<>"|?*'.includes(ch) || code < 0x20 || code === 0x7f) {
      return false
    }
  }
  return true
}

function stripWinExtendedPrefix(raw: string): string {
  if (raw.startsWith('\\\\?\\UNC\\') || raw.startsWith('\\\\?\\unc\\')) {
    return `\\\\${raw.slice(8)}`
  }
  if (raw.startsWith('\\\\?\\') || raw.startsWith('\\\\.\\')) {
    return raw.slice(4)
  }
  return raw
}

function isAbsoluteCrossPlatform(raw: string): boolean {
  const s = stripWinExtendedPrefix(raw)
  if (s.startsWith('/') || s.startsWith('\\')) return true
  return (
    s.length >= 3 &&
    /[A-Za-z]/.test(s[0]) &&
    s[1] === ':' &&
    (s[2] === '/' || s[2] === '\\')
  )
}

function splitAndNormalizePath(raw: string): { root: string; parts: string[] } | null {
  const stripped = stripWinExtendedPrefix(raw)
  if (!stripped) return null

  let root = ''
  let rest = stripped

  if (stripped.startsWith('\\\\') || stripped.startsWith('//')) {
    const segs = stripped.slice(2).split(/[/\\]/).filter(Boolean)
    if (segs.length < 2) return null
    root = `//${segs[0].toLowerCase()}/${segs[1].toLowerCase()}`
    const parts: string[] = []
    for (const seg of segs.slice(2)) {
      if (seg === '.') continue
      if (seg === '..') {
        if (parts.length === 0) return null
        parts.pop()
      } else {
        parts.push(seg)
      }
    }
    return { root, parts }
  }

  if (stripped.length >= 2 && /[A-Za-z]/.test(stripped[0]) && stripped[1] === ':') {
    if (stripped.length === 2 || (stripped[2] !== '/' && stripped[2] !== '\\')) {
      return null // reject drive-relative paths like `C:MEMORY.md`
    }
    root = `${stripped[0].toLowerCase()}:`
    rest = stripped.slice(3)
  } else if (stripped.startsWith('/') || stripped.startsWith('\\')) {
    root = '/'
    rest = stripped.slice(1)
  }

  const parts: string[] = []
  for (const seg of rest.split(/[/\\]/)) {
    if (!seg || seg === '.') continue
    if (seg === '..') {
      if (parts.length === 0) return null
      parts.pop()
      continue
    }
    parts.push(seg)
  }
  return { root, parts }
}

// ============================================================================
// Pure tool_call policy evaluator & pi extension entrypoint
// ============================================================================

export function evaluateToolCall(
  policy: ExecutionPolicy,
  toolName: string,
  input: Record<string, unknown> | undefined,
  botHome?: string,
): ToolCallGateDecision {
  if (policy === 'full') return { allow: true }

  const normalizedTool = toolName.trim().toLowerCase()

  if (policy === 'read_only') {
    if (READ_ONLY_SAFE_TOOLS.has(normalizedTool)) {
      return { allow: true }
    }
    if (SHELL_TOOLS.has(normalizedTool)) {
      const cmd = typeof input?.command === 'string' ? input.command : ''
      if (commandAllowed(cmd)) return { allow: true }
      return { allow: false, reason: LOOK_AROUND_REFUSAL }
    }
    return { allow: false, reason: LOOK_AROUND_REFUSAL }
  }

  // `memory_only`
  if (!MEMORY_ONLY_FILE_TOOLS.has(normalizedTool)) {
    return { allow: false, reason: MEMORY_ONLY_REFUSAL }
  }
  const home = (botHome ?? '').trim()
  if (!home) {
    return { allow: false, reason: MEMORY_ONLY_REFUSAL }
  }
  const rawPath =
    typeof input?.path === 'string'
      ? input.path
      : typeof input?.file_path === 'string'
        ? input.file_path
        : ''
  if (!rawPath.trim()) {
    return { allow: false, reason: MEMORY_ONLY_REFUSAL }
  }
  if (memoryPathAllowed(home, rawPath)) {
    return { allow: true }
  }
  return { allow: false, reason: MEMORY_ONLY_REFUSAL }
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export default function (pi: any): void {
  const rawPolicy = (process.env.MT_BOT_EXEC_POLICY ?? '').trim()
  if (!rawPolicy || typeof pi?.on !== 'function') return

  const policy = parseExecutionPolicy(rawPolicy)
  if (policy === 'full') return

  const botHome = (process.env.MT_BOT_HOME ?? '').trim()

  // Fail-closed: an unrecognized non-empty policy blocks every tool call.
  if (policy === null) {
    pi.on('tool_call', () => ({ block: true, reason: UNKNOWN_POLICY_REFUSAL }))
    return
  }

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  pi.on('tool_call', (event: any) => {
    try {
      const toolName = typeof event?.toolName === 'string' ? event.toolName : ''
      const input =
        event?.input && typeof event.input === 'object'
          ? (event.input as Record<string, unknown>)
          : undefined
      const decision = evaluateToolCall(policy, toolName, input, botHome)
      if (decision.allow) return undefined
      return { block: true, reason: decision.reason }
    } catch {
      // Fail-closed: never allow a tool call to slip through on an unexpected error.
      return {
        block: true,
        reason: policy === 'memory_only' ? MEMORY_ONLY_REFUSAL : LOOK_AROUND_REFUSAL,
      }
    }
  })
}
