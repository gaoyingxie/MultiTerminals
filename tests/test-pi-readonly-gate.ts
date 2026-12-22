import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import piReadonlyGate, {
  LOOK_AROUND_REFUSAL,
  MEMORY_ONLY_REFUSAL,
  commandAllowed,
  evaluateToolCall,
  memoryPathAllowed,
  parseExecutionPolicy,
} from '../src-tauri/pi-readonly-gate.ts'

function withEnv(
  vars: Record<string, string | undefined>,
  fn: () => void,
): void {
  const prev = new Map<string, string | undefined>()
  for (const key of Object.keys(vars)) {
    prev.set(key, process.env[key])
    const next = vars[key]
    if (next === undefined) delete process.env[key]
    else process.env[key] = next
  }
  try {
    fn()
  } finally {
    for (const [key, value] of prev) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  }
}

test('parseExecutionPolicy handles known values and returns null for empty or unknown', () => {
  assert.equal(parseExecutionPolicy('read_only'), 'read_only')
  assert.equal(parseExecutionPolicy('  MEMORY_ONLY  '), 'memory_only')
  assert.equal(parseExecutionPolicy('full'), 'full')
  assert.equal(parseExecutionPolicy(''), null)
  assert.equal(parseExecutionPolicy(undefined), null)
  assert.equal(parseExecutionPolicy('readonly'), null)
})

test('commandAllowed permits safe git, gh, search, and wrapped read-only commands', () => {
  const allowed = [
    'git status',
    'git status --short --branch',
    'git -C src-tauri status',
    'git --no-pager log -n 5 --oneline',
    'git log -n 5 --format="%h %s"',
    'git show HEAD --stat',
    'git show HEAD:src-tauri/Cargo.toml',
    'git diff --stat',
    'git diff --stat HEAD~1',
    'git branch',
    'git branch -a',
    'git branch -r',
    'git branch --all',
    'git branch --remotes',
    'git rev-parse --abbrev-ref HEAD',
    'git ls-files -m -o',
    'git worktree list --porcelain',
    'gh pr view 42 --json title,state',
    'gh pr list --state open',
    'gh pr checks 42',
    'gh pr diff 42',
    'gh issue view 7',
    'gh issue list',
    'gh run view 99',
    'gh run list --limit 5',
    'gh pr view 42 --hostname github.com',
    'gh pr list -R owner/repo',
    'rg TODO src',
    'fd -e ts src',
    'findstr /s /i foo src\\main.rs',
    'where git',
    'which rg',
    'ls -la src',
    'dir src-tauri',
    'cat README.md',
    'head -n 20 README.md',
    'tail -n 20 README.md',
    'wc -l README.md',
    'tree src/shared',
    "bash -lc 'git status --short'",
    "sh -c 'rg TODO src'",
    'cmd /c "git status"',
    'cmd /c git diff --stat',
    'powershell -Command "git log -n 3"',
    'pwsh -NoProfile -Command "git worktree list"',
  ]
  for (const cmd of allowed) {
    assert.equal(commandAllowed(cmd), true, `expected allowed: ${cmd}`)
  }
})

test('commandAllowed rejects shell injection, wrappers, and dangerous flags (fail-closed)', () => {
  const denied = [
    '',
    '   ',
    'git status | cat',
    'git status || rm -rf /',
    'git status && whoami',
    'git status & del foo',
    'git status ; id',
    'git status > out.txt',
    'git status >> out.txt',
    'cat < secret.txt',
    'git show `whoami`',
    'git show $(whoami)',
    'cat $HOME/.ssh/id_rsa',
    'cat ${HOME}/.ssh/id_rsa',
    'cat %USERPROFILE%\\.ssh\\id_rsa',
    'cat !USERPROFILE!\\secret',
    'git status\nrm -rf /',
    'git status\rdir',
    'cat *.txt',
    'ls ~/.ssh',
    'ls --dir=~/.ssh',
    'bash -lc "sh -c \'pwsh -Command git status\'"',
    '(git status)',
    'rg "unclosed src',
    'cmd /c "git status & del foo"',
    "cmd /c 'git status & del foo'",
    "cmd /c 'git status'",
    'cmd /c "git status\\" & calc"',
    "bash -lc 'git status; rm -rf /'",
    "bash -lc 'git status' && id",
    "bash -c 'git $0' status",
    'powershell -EncodedCommand Z2l0IHN0YXR1cw==',
    'powershell -enc Z2l0IHN0YXR1cw==',
    'pwsh -ec Z2l0IHN0YXR1cw==',
    'powershell -e Z2l0IHN0YXR1cw==',
    'powershell -File evil.ps1',
    'powershell -NoProfile -Command "git status; Start-Process calc"',
    './git status',
    '/usr/bin/git status',
    'C:\\Program Files\\Git\\bin\\git.exe status',
    'GIT_PAGER=evil git log',
    '"git" status',
    'git -c core.pager=evil status',
    'git -c diff.external=evil diff',
    'git --exec-path=/tmp/evil status',
    'git diff --output=leak.patch',
    'git diff --ext-diff',
    'git diff --textconv',
    'git diff --no-index /etc/passwd /dev/null',
    'git log --exec=whoami',
    'git status :!secret',
    'git status :(attr:foo)',
    'git branch new-branch',
    'git branch -D main',
    'git worktree add ../wt',
    'git commit -m nope',
    'git push origin main',
    'gh pr view 123 -X POST',
    'gh pr view 123 --method=DELETE',
    'gh pr view 123 -f body=hi',
    'gh pr view 123 -F body=@file',
    'gh pr view 123 --field a=b',
    'gh pr view 123 --raw-field a=b',
    'gh pr view 123 --input body.json',
    'gh pr view 123 --web',
    'gh pr view 123 -w',
    'gh pr view 123 --hostname evil.com',
    'gh pr list -R evil.com/owner/repo',
    'gh pr create --title x',
    'gh api /repos/a/b',
    'rg --pre evil foo src',
    'rg --pre=evil foo src',
    'rg --hostname-bin evil foo src',
    'fd -x rm',
    'fd -X rm',
    'fd --exec rm',
    'fd --exec-batch rm',
    'fd -Hx rm',
    'tail -f app.log',
    'tree -o out.txt',
    'rm -rf .',
    'node -e "process.exit(0)"',
    'find . -exec rm {} ;',
  ]
  for (const cmd of denied) {
    assert.equal(commandAllowed(cmd), false, `expected denied: ${cmd}`)
  }
})

test('memoryPathAllowed enforces MEMORY.md and memory/*.md boundary and blocks traversal', () => {
  const home = 'C:\\data\\bots\\alpha'
  assert.equal(memoryPathAllowed(home, 'C:\\data\\bots\\alpha\\MEMORY.md'), true)
  assert.equal(memoryPathAllowed(home, 'C:/data/bots/alpha/memory/2026-04-01.md'), true)
  assert.equal(memoryPathAllowed(home, 'MEMORY.md'), true)
  assert.equal(memoryPathAllowed(home, 'memory/notes.md'), true)
  assert.equal(memoryPathAllowed(home, '\\\\?\\C:\\data\\bots\\alpha\\MEMORY.md'), true)
  assert.equal(memoryPathAllowed(home, 'C:\\DATA\\BOTS\\ALPHA\\memory\\Today.MD'), true)

  const denied = [
    '',
    'SOUL.md',
    'C:\\data\\bots\\alpha\\SOUL.md',
    'C:\\data\\bots\\alpha\\bot.json',
    'memory/../../SOUL.md',
    'memory/../SOUL.md',
    'memory/../../alpha/MEMORY.md',
    'C:\\data\\bots\\alpha2\\MEMORY.md',
    'D:\\data\\bots\\alpha\\MEMORY.md',
    'C:MEMORY.md',
    '\\\\evil\\share\\MEMORY.md',
    'C:\\data\\bots\\alpha\\memory\\sub\\nested.md',
    'C:\\data\\bots\\alpha\\memory\\note.txt',
    'C:\\data\\bots\\alpha\\memory\\.md',
    'C:\\data\\bots\\alpha\\memory\\.hidden.md',
    'C:\\data\\bots\\alpha\\memory\\CON.md',
    'C:\\data\\bots\\alpha\\memory\\note.md.',
    'C:\\data\\bots\\alpha\\memory\\note.md ',
    'C:\\data\\bots\\alpha\\MEMORY.md:ads',
  ]
  for (const candidate of denied) {
    assert.equal(memoryPathAllowed(home, candidate), false, `expected denied path: ${candidate}`)
  }
})

test('memoryPathAllowed checks real directories on disk without allowing escape', () => {
  const root = mkdtempSync(join(tmpdir(), 'mt-pi-ro-gate-'))
  try {
    const botHome = join(root, 'alpha')
    const memDir = join(botHome, 'memory')
    mkdirSync(memDir, { recursive: true })
    writeFileSync(join(botHome, 'MEMORY.md'), '# Memory\n')
    writeFileSync(join(botHome, 'SOUL.md'), '# Soul\n')

    assert.equal(memoryPathAllowed(botHome, join(botHome, 'MEMORY.md')), true)
    assert.equal(memoryPathAllowed(botHome, join(memDir, '2026-04-01.md')), true)
    assert.equal(memoryPathAllowed(botHome, join(botHome, 'SOUL.md')), false)
    assert.equal(memoryPathAllowed(botHome, join(memDir, '..', 'SOUL.md')), false)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('evaluateToolCall enforces read_only and memory_only policies accurately', () => {
  // read_only
  for (const tool of ['read', 'grep', 'find', 'ls', 'READ']) {
    assert.deepEqual(evaluateToolCall('read_only', tool, { path: 'src/app.ts' }), { allow: true })
  }
  assert.deepEqual(
    evaluateToolCall('read_only', 'bash', { command: 'git status --short' }),
    { allow: true },
  )
  assert.deepEqual(
    evaluateToolCall('read_only', 'powershell', { command: 'rg TODO src' }),
    { allow: true },
  )
  for (const tool of ['write', 'edit', 'replace', 'insert', 'codemode', 'subagent']) {
    const res = evaluateToolCall('read_only', tool, { path: 'README.md' })
    assert.equal(res.allow, false)
    if (!res.allow) assert.equal(res.reason, LOOK_AROUND_REFUSAL)
  }
  const badBash = evaluateToolCall('read_only', 'bash', { command: 'git commit -m x' })
  assert.equal(badBash.allow, false)
  if (!badBash.allow) assert.equal(badBash.reason, LOOK_AROUND_REFUSAL)

  // memory_only
  const home = 'C:\\data\\bots\\alpha'
  assert.deepEqual(
    evaluateToolCall('memory_only', 'read', { path: 'MEMORY.md' }, home),
    { allow: true },
  )
  assert.deepEqual(
    evaluateToolCall('memory_only', 'write', { path: 'memory/2026-04-01.md' }, home),
    { allow: true },
  )
  assert.deepEqual(
    evaluateToolCall('memory_only', 'edit', { file_path: 'C:\\data\\bots\\alpha\\MEMORY.md' }, home),
    { allow: true },
  )
  const memBash = evaluateToolCall('memory_only', 'bash', { command: 'git status' }, home)
  assert.equal(memBash.allow, false)
  if (!memBash.allow) assert.equal(memBash.reason, MEMORY_ONLY_REFUSAL)

  const memEscape = evaluateToolCall('memory_only', 'write', { path: 'memory/../../SOUL.md' }, home)
  assert.equal(memEscape.allow, false)
  if (!memEscape.allow) assert.equal(memEscape.reason, MEMORY_ONLY_REFUSAL)

  const memNoHome = evaluateToolCall('memory_only', 'read', { path: 'MEMORY.md' }, '')
  assert.equal(memNoHome.allow, false)
  if (!memNoHome.allow) assert.equal(memNoHome.reason, MEMORY_ONLY_REFUSAL)
})

test('pi-readonly-gate hook blocks disallowed calls in read_only and memory_only modes', () => {
  withEnv({ MT_BOT_EXEC_POLICY: 'read_only', MT_BOT_HOME: 'C:\\data\\bots\\alpha' }, () => {
    const handlers = new Map<string, (event: unknown) => unknown>()
    piReadonlyGate({
      on(name: string, fn: (event: unknown) => unknown) {
        handlers.set(name, fn)
      },
    })
    const handler = handlers.get('tool_call')
    assert.ok(handler, 'expected tool_call handler to be registered')

    assert.equal(handler({ toolName: 'read', input: { path: 'README.md' } }), undefined)
    assert.equal(
      handler({ toolName: 'bash', input: { command: 'git log -n 5 --oneline' } }),
      undefined,
    )
    assert.deepEqual(handler({ toolName: 'write', input: { path: 'README.md' } }), {
      block: true,
      reason: LOOK_AROUND_REFUSAL,
    })
    assert.deepEqual(
      handler({ toolName: 'bash', input: { command: 'cmd /c "git status & del foo"' } }),
      { block: true, reason: LOOK_AROUND_REFUSAL },
    )
  })

  withEnv({ MT_BOT_EXEC_POLICY: 'memory_only', MT_BOT_HOME: 'C:\\data\\bots\\alpha' }, () => {
    const handlers = new Map<string, (event: unknown) => unknown>()
    piReadonlyGate({
      on(name: string, fn: (event: unknown) => unknown) {
        handlers.set(name, fn)
      },
    })
    const handler = handlers.get('tool_call')
    assert.ok(handler, 'expected tool_call handler to be registered')

    assert.equal(handler({ toolName: 'read', input: { path: 'MEMORY.md' } }), undefined)
    assert.equal(handler({ toolName: 'edit', input: { path: 'memory/today.md' } }), undefined)
    assert.deepEqual(handler({ toolName: 'read', input: { path: 'SOUL.md' } }), {
      block: true,
      reason: MEMORY_ONLY_REFUSAL,
    })
    assert.deepEqual(handler({ toolName: 'bash', input: { command: 'git status' } }), {
      block: true,
      reason: MEMORY_ONLY_REFUSAL,
    })
  })
})

test('pi-readonly-gate is a no-op when unset/full and fails closed on unknown policy', () => {
  withEnv({ MT_BOT_EXEC_POLICY: undefined, MT_BOT_HOME: undefined }, () => {
    let registered = false
    piReadonlyGate({
      on() {
        registered = true
      },
    })
    assert.equal(registered, false)
  })

  withEnv({ MT_BOT_EXEC_POLICY: 'full' }, () => {
    let registered = false
    piReadonlyGate({
      on() {
        registered = true
      },
    })
    assert.equal(registered, false)
  })

  withEnv({ MT_BOT_EXEC_POLICY: 'invalid_policy_name' }, () => {
    const handlers = new Map<string, (event: unknown) => unknown>()
    piReadonlyGate({
      on(name: string, fn: (event: unknown) => unknown) {
        handlers.set(name, fn)
      },
    })
    const handler = handlers.get('tool_call')
    assert.ok(handler, 'expected fail-closed tool_call handler for unknown policy')
    const result = handler({ toolName: 'read', input: { path: 'README.md' } }) as {
      block: boolean
      reason: string
    }
    assert.equal(result.block, true)
    assert.match(result.reason, /fail-closed/)
  })
})
