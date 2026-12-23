/**
 * What pi loaded, read from pi's own resource loader.
 *
 * # Why this exists
 *
 * The chat surface's startup card wants to say what the terminal's startup page
 * says: `[Context] [Skills] [Prompts] [Extensions]`. Only pi knows that. Its RPC
 * `get_commands` answers a different question — the slash commands the session can
 * run — so a card built from it reports 38 "extension commands" where the terminal
 * lists 16 extension modules, misses the extensions that register no command, and
 * cannot name a single context file.
 *
 * `DefaultResourceLoader` is the class pi's own TUI fills that page from, and the
 * package exports it. This script builds one for the same `cwd` and prints the four
 * lists, plus the MCP servers `mcp.json` enables there: the same source, so the
 * same answer.
 *
 * # Why a separate process
 *
 * The chat's pi is spawned by the app in `--mode rpc`, whose vocabulary has no
 * request for this. Rather than teach the app to re-scan settings and packages —
 * a second implementation that would drift — the app asks pi itself, once, and
 * keeps the answer.
 *
 * # Usage
 *
 *     node pi-resources.mjs <pi-shim> <cwd> [extension …]
 *
 * `<pi-shim>` is the `pi` the app would run; the package is resolved from its
 * neighbours so a global npm install and a portable one both work. Every failure
 * is reported on stderr with a non-zero exit, and the card then falls back to the
 * command catalog it can get over RPC.
 */

const [shim, cwd, ...extensions] = process.argv.slice(2)
if (!shim || !cwd) {
  process.stderr.write('usage: pi-resources.mjs <pi-shim> <cwd> [extension …]\n')
  process.exit(2)
}

const MARKER = '__PI_RESOURCES__'

const { createRequire } = await import('node:module')
const { pathToFileURL } = await import('node:url')
const { homedir } = await import('node:os')

/**
 * The package behind the shim.
 *
 * `require.resolve` is tried first because it follows whatever install layout the
 * shim came from. For this package it answers `ERR_PACKAGE_PATH_NOT_EXPORTED` —
 * pi publishes an `import` condition only — so the neighbour lookup is the one
 * that normally wins: an npm shim sits in `<npm root>`, next to `node_modules`.
 */
function packageEntry() {
  try {
    return createRequire(shim).resolve('@earendil-works/pi-coding-agent')
  } catch {
    const { dirname, join } = createRequire(import.meta.url)('node:path')
    return join(dirname(shim), 'node_modules', '@earendil-works', 'pi-coding-agent', 'dist', 'index.js')
  }
}

const entry = packageEntry()
const pi = await import(pathToFileURL(entry).href).catch((error) => {
  process.stderr.write(`pi-resources: cannot load ${entry}: ${error.message}\n`)
  process.exit(1)
})

/**
 * The MCP servers pi would connect for `cwd`, read by pi's own `mcp.json` loader.
 *
 * # Why the deep path
 *
 * `loadMcpConfig` is not on the package entry — only its types are — so the
 * module has to be imported by path, next to `dist/index.js`. That path is pi's
 * internal layout, so every failure here (an older pi without it, a moved file,
 * a malformed `mcp.json`) degrades to `[]`: the card then shows what the running
 * session reports over RPC instead of taking the probe down.
 *
 * # Why a whitelist
 *
 * An `mcp.json` entry carries the credential — `env`, `headers`, `auth`, the
 * `url` query string. Only the five fields the card draws are copied out, so no
 * secret can reach `workspace.json`, the IPC answer, or a screenshot.
 */
async function mcpServers() {
  try {
    const config = await import(new URL('./extensions/mcp/config.js', pathToFileURL(entry).href).href)
    const loaded = await config.loadMcpConfig({ agentDir: pi.getAgentDir(), cwd, projectTrusted: true })
    return (loaded?.servers ?? [])
      .filter((server) => typeof server?.name === 'string' && server.name.length > 0)
      // `enabled: false` is how a project turns a global server off; pi still
      // returns it so `/mcp` can turn it back on, but this session never sees it.
      .filter((server) => server.config?.enabled !== false)
      .map((server) => {
        const settings = server.config && typeof server.config === 'object' ? server.config : {}
        return {
          name: server.name,
          transport: 'url' in settings && settings.url ? 'http' : 'stdio',
          scope: server.scope === 'global' || server.scope === 'project' ? server.scope : undefined,
          exposure: typeof settings.exposure === 'string' ? settings.exposure : undefined,
          description: typeof settings.description === 'string' ? settings.description : undefined
        }
      })
  } catch (error) {
    process.stderr.write(`pi-resources: no MCP servers: ${error?.message ?? error}\n`)
    return []
  }
}
const loader = new pi.DefaultResourceLoader({
  cwd,
  agentDir: pi.getAgentDir(),
  // The app's own extensions ride the command line (`-e`), not any config file, so
  // the loader has to be told about them or the card would under-report what this
  // very session loaded.
  additionalExtensionPaths: extensions
})
await loader.reload()

/** The files pi injects as context: system prompt, appended prompts, AGENTS.md. */
const context = [
  loader.getSystemPromptSource()?.path,
  ...loader.getAppendSystemPromptSources().map((source) => source.path),
  ...loader.getAgentsFiles().agentsFiles.map((file) => file.path)
].filter((path) => typeof path === 'string' && path.length > 0)

const resources = {
  cwd,
  home: homedir(),
  context,
  skills: loader.getSkills().skills.map((skill) => skill.name),
  prompts: loader.getPrompts().prompts.map((template) => template.name),
  // Config only: what `mcp.json` enables. Servers an extension registers at
  // runtime (`pi.registerMcpServer`) never reach this list — the session reports
  // those over RPC, and the chat surface merges both.
  mcpServers: await mcpServers(),
  // `hidden` is how pi marks the extensions its own startup page leaves out; the
  // card leaves them out for the same reason.
  extensions: loader
    .getExtensions()
    .extensions.filter((extension) => !extension.hidden)
    .map((extension) => ({
      path: extension.path,
      source: extension.sourceInfo?.source ?? 'local',
      baseDir: extension.sourceInfo?.baseDir
    }))
}

process.stdout.write(`${MARKER}${JSON.stringify(resources)}\n`)
