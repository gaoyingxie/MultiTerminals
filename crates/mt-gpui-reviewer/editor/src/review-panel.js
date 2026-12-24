// The right-hand Review panel: where the comments of the open presentation are listed, filtered,
// edited and sent to the agent terminal working on the file.
import { MODE_LABEL, STATUS, STATUS_LABEL } from './review-store.js'

const element = (tag, className, text) => {
  const node = document.createElement(tag)
  if (className) node.className = className
  if (text !== undefined) node.textContent = text
  return node
}

const TYPE_NAME = { shape: 'Shape', picture: 'Picture', table: 'Table', chart: 'Chart', group: 'Group', unknown: 'Element' }
const KIND_TAG = { chat: 'Chat', terminal: 'Terminal', new: 'New' }

/** `[Chat] Greeting · claude (idle)`, `[Terminal] Claude Code (working)`, `[New] Claude Chat`. */
function optionLabel(target) {
  const tag = KIND_TAG[target.kind] ?? 'Target'
  if (target.kind === 'chat') {
    const meta = []
    if (target.agent) meta.push(target.agent)
    if (target.state) meta.push(`(${target.state})`)
    const name = target.title || target.agent || 'Chat'
    return `[${tag}] ${name}${meta.length ? ` · ${meta.join(' ')}` : ''}`
  }
  if (target.kind === 'terminal') {
    const name = (target.title && target.title !== 'Terminal' ? target.title : null) || target.agent || target.title || 'Terminal'
    return `[${tag}] ${name}${target.state ? ` (${target.state})` : ''}`
  }
  return `[${tag}] ${target.title || target.targetKey || ''}`
}

/** One option line from the label, plus the last message as a hover hint where there is one. */
function targetOption(target) {
  const option = element('option', '', optionLabel(target))
  option.value = target.targetKey || target.id || ''
  if (target.detail) option.title = target.detail
  return option
}

export function createReviewPanel({ root, store, state, actions }) {
  const fileLine = root.querySelector('#rp-file')
  const fileHintInput = root.querySelector('#rp-file-hint')
  const countLine = root.querySelector('#rp-count')
  const terminalSelect = root.querySelector('#rp-terminal')
  const refreshButton = root.querySelector('#rp-refresh-targets')
  const sendButton = root.querySelector('#rp-send-all')
  const statusLine = root.querySelector('#rp-status')
  const list = root.querySelector('#rp-list')
  const showSentInput = root.querySelector('#rp-show-sent')
  const resolveSentButton = root.querySelector('#rp-resolve-sent')
  const clearResolvedButton = root.querySelector('#rp-clear-resolved')
  const filterSlideButtons = [...root.querySelectorAll('[data-filter-slide]')]
  const filterStatusButtons = [...root.querySelectorAll('[data-filter-status]')]

  let editingId = null
  let editingText = ''
  let targetSignature = ''

  function visibleComments() {
    return store.numbered().filter((comment) => {
      if (state.filterSlide === 'current' && comment.slideIndex !== state.currentSlide) return false
      if (state.filterStatus !== 'any' && comment.status !== state.filterStatus) return false
      return true
    })
  }

  function statusCounts() {
    const counts = { pending: 0, sent: 0, resolved: 0, any: store.comments.length }
    for (const comment of store.comments) counts[comment.status] = (counts[comment.status] ?? 0) + 1
    return counts
  }

  function fileState() {
    if (state.resolveState === 'ready') {
      const path = state.identity?.relativePath || ''
      return { text: `✓ ${path}`, tone: 'ok', title: state.identity?.workspacePath ? `${state.identity.workspacePath}/${path}` : path }
    }
    if (state.resolveState === 'resolving') return { text: 'Identifying workspace file…', tone: 'muted', title: '' }
    if (state.resolveState === 'error') return { text: `Could not connect to the workspace: ${state.resolveError || 'Unknown error'}`, tone: 'error', title: '' }
    if (state.resolveState === 'unmatched') {
      return {
        text: 'No matching file found in the workspace (you can still send, or enter a path or file name)',
        tone: 'warn',
        title: 'No matching file was found in this workspace. You can still send; entering a path or file name helps the chat locate the file more accurately (comments are stored locally only)'
      }
    }
    if (state.resolveState === 'idle') return { text: 'Open a presentation to identify the file', tone: 'muted', title: '' }
    return { text: '', tone: 'muted', title: '' }
  }

  function renderHeader() {
    const file = fileState()
    fileLine.textContent = file.text
    fileLine.dataset.tone = file.tone
    fileLine.title = file.title || file.text

    const unmatched = state.resolveState === 'unmatched'
    fileHintInput.hidden = !unmatched
    if (unmatched) {
      const hint = state.filePathHint || ''
      if (fileHintInput.value !== hint) fileHintInput.value = hint
    }

    countLine.textContent = String(store.comments.length)

    const targets = state.targets || []
    const signature = targets
      .map((target) => [target.targetKey, target.kind, target.title, target.agent, target.state, target.detail].join(':'))
      .join('|')
    if (signature !== targetSignature) {
      targetSignature = signature
      terminalSelect.replaceChildren()
      if (targets.length === 0) {
        const option = element('option', '', state.targetsLoading ? 'Loading chats and terminals…' : 'No chats or terminals available to send to')
        option.value = ''
        terminalSelect.append(option)
      } else {
        for (const target of targets) terminalSelect.append(targetOption(target))
      }
    }
    terminalSelect.value = state.targetKey || ''
    terminalSelect.disabled = targets.length === 0
    refreshButton.disabled = Boolean(state.targetsLoading)

    const counts = statusCounts()
    const pending = counts.pending
    const hasFile = Boolean(state.identity?.relativePath) || state.resolveState === 'unmatched'
    sendButton.textContent = `Send pending (${pending})`
    sendButton.disabled = Boolean(state.sending) || pending === 0 || !hasFile || !state.targetKey
    sendButton.title = !hasFile
      ? 'No matching workspace file; cannot send'
      : !state.targetKey
        ? 'Choose a send target first'
        : `Send ${pending} pending comment${pending === 1 ? '' : 's'} to ${targetLabel()}`

    showSentInput.checked = Boolean(state.showSentOnCanvas)
    resolveSentButton.textContent = `Resolve all sent (${counts.sent})`
    resolveSentButton.disabled = Boolean(state.sending) || counts.sent === 0
    resolveSentButton.title = counts.sent === 0 ? 'No sent comments waiting for review' : `Mark ${counts.sent} sent comment${counts.sent === 1 ? '' : 's'} as resolved`
    clearResolvedButton.textContent = `Clear resolved (${counts.resolved})`
    clearResolvedButton.disabled = counts.resolved === 0
    clearResolvedButton.title = counts.resolved === 0 ? 'No resolved comments to clear' : `Remove ${counts.resolved} resolved comment${counts.resolved === 1 ? '' : 's'} from the list and storage`

    if (state.sendMessage) {
      statusLine.hidden = false
      statusLine.textContent = state.sendMessage
      statusLine.dataset.tone = 'ok'
    } else {
      const problem = state.sendError || state.saveError || state.targetError
      statusLine.hidden = !problem
      statusLine.textContent = problem || ''
      statusLine.dataset.tone = 'error'
    }

    for (const button of filterSlideButtons) {
      button.setAttribute('aria-pressed', String(button.dataset.filterSlide === state.filterSlide))
    }
    for (const button of filterStatusButtons) {
      const value = button.dataset.filterStatus
      button.textContent = `${value === 'any' ? 'All' : STATUS_LABEL[value] ?? value} (${counts[value] ?? 0})`
      button.setAttribute('aria-pressed', String(value === state.filterStatus))
    }
  }

  function targetLabel() {
    const target = (state.targets || []).find((candidate) => candidate.targetKey === state.targetKey)
    if (!target) return ''
    const tag = KIND_TAG[target.kind] ?? 'Target'
    return `${tag} "${target.title || target.id}"`
  }

  function excerptFor(comment) {
    if (comment.mode === 'element' && comment.node) {
      const text = String(comment.node.textPreview || '').trim()
      return text ? `"${text}"` : `${TYPE_NAME[comment.node.type] ?? 'Element'} · ${comment.node.name || comment.node.id || ''}`
    }
    const names = (comment.elements || []).slice(0, 3).map((node) => node.textPreview || node.name || node.type)
    return names.filter(Boolean).length ? names.join(' · ') : '(region)'
  }

  /** Enters edit mode for a card and puts the caret in its textarea, ready to type. */
  function beginEdit(comment) {
    editingId = comment.id
    editingText = comment.text
    render()
    const editor = list.querySelector('.rp-edit')
    if (editor instanceof HTMLTextAreaElement) {
      editor.focus()
      const end = editor.value.length
      editor.setSelectionRange(end, end)
    }
  }

  /**
   * Where the caret sits in the edit textarea when it is focused. A list rebuild (for example a
   * target refresh finishing mid-edit) replaces the textarea, so the caret is put back afterwards
   * instead of focus silently falling out of the editor.
   */
  function activeEditorSelection() {
    const active = document.activeElement
    if (!list.contains(active) || !(active instanceof HTMLTextAreaElement) || !active.classList.contains('rp-edit')) {
      return null
    }
    return { start: active.selectionStart, end: active.selectionEnd, direction: active.selectionDirection }
  }

  function restoreEditorFocus(saved) {
    if (!saved) return
    const editor = list.querySelector('.rp-edit')
    if (!(editor instanceof HTMLTextAreaElement)) return
    editor.focus()
    try {
      if (saved.direction) editor.setSelectionRange(saved.start, saved.end, saved.direction)
      else editor.setSelectionRange(saved.start, saved.end)
    } catch {
      // The caret position is best effort; the editor keeps focus either way.
    }
  }

  function renderCard(comment) {
    const card = element('article', 'rp-card')
    card.dataset.id = comment.id
    if (comment.id === state.selectedId) card.classList.add('rp-selected')
    if (comment.status === STATUS.resolved) card.classList.add('rp-resolved')

    const head = element('div', 'rp-card-head')
    head.append(element('span', 'rp-num', `#${comment.number}`))
    head.append(element('span', 'rp-slide', `Slide ${comment.slideIndex + 1}`))
    head.append(element('span', 'rp-mode', MODE_LABEL[comment.mode] ?? comment.mode))
    head.append(element('span', `rp-status rp-status-${comment.status}`, STATUS_LABEL[comment.status] ?? comment.status))
    card.append(head)

    card.append(element('div', 'rp-excerpt', excerptFor(comment)))

    if (editingId === comment.id) {
      const editor = element('textarea', 'rp-edit')
      editor.value = editingText
      editor.rows = 3
      editor.addEventListener('input', () => {
        editingText = editor.value
      })
      card.append(editor)
      const editActions = element('div', 'rp-actions')
      const save = element('button', 'rp-link rp-save', 'Save')
      save.type = 'button'
      save.addEventListener('click', () => {
        const text = editingText.trim()
        if (!text) {
          editor.focus()
          return
        }
        actions.edit(comment.id, text)
        editingId = null
        render()
      })
      const cancel = element('button', 'rp-link', 'Cancel')
      cancel.type = 'button'
      cancel.addEventListener('click', () => {
        editingId = null
        render()
      })
      editActions.append(save, cancel)
      card.append(editActions)
      return card
    }

    card.append(element('div', 'rp-text', comment.text))
    if (comment.elementChanged) card.append(element('div', 'rp-changed', 'Element changed (using previous position)'))

    const row = element('div', 'rp-actions')
    const add = (label, handler, disabled = false) => {
      const button = element('button', 'rp-link', label)
      button.type = 'button'
      button.disabled = disabled
      button.addEventListener('click', handler)
      row.append(button)
      return button
    }
    add('Locate', () => actions.locate(comment))
    add('Send', () => actions.sendOne(comment), comment.status === STATUS.resolved || Boolean(state.sending))
    add('Edit', () => beginEdit(comment))
    add('Delete', () => actions.remove(comment.id))
    add(comment.status === STATUS.resolved ? 'Reopen' : 'Mark resolved', () => actions.toggleResolved(comment.id))
    card.append(row)
    return card
  }

  function renderList() {
    const savedSelection = activeEditorSelection()
    list.replaceChildren()
    const comments = visibleComments()
    if (comments.length === 0) {
      const empty = element('div', 'rp-empty')
      if (store.comments.length === 0) {
        empty.textContent = 'Click an element or drag a region on the slide to add a comment.'
      } else if (state.filterStatus === STATUS.pending && store.pending().length === 0) {
        empty.textContent =
          'This round of comments has been sent. Keep selecting or dragging on the slide to start a new round, or switch to "Sent" to review and resolve them in one click.'
      } else {
        empty.textContent = 'No comments match the current filter.'
      }
      list.append(empty)
      return
    }
    for (const comment of comments) list.append(renderCard(comment))
    restoreEditorFocus(savedSelection)
  }

  function render() {
    renderHeader()
    renderList()
  }

  terminalSelect.addEventListener('change', () => actions.chooseTarget(terminalSelect.value))
  fileHintInput.addEventListener('input', () => actions.setFilePathHint(fileHintInput.value))
  refreshButton.addEventListener('click', () => actions.refreshTargets())
  sendButton.addEventListener('click', () => actions.sendAll())
  showSentInput.addEventListener('change', () => actions.setShowSent(showSentInput.checked))
  resolveSentButton.addEventListener('click', () => actions.resolveAllSent())
  clearResolvedButton.addEventListener('click', () => actions.clearResolved())
  for (const button of filterSlideButtons) {
    button.addEventListener('click', () => actions.setFilterSlide(button.dataset.filterSlide))
  }
  for (const button of filterStatusButtons) {
    button.addEventListener('click', () => actions.setFilterStatus(button.dataset.filterStatus))
  }
  // A click inside the card selects it, except on its controls: clicking the edit textarea (or
  // any other form control) must never rebuild the list under the pointer, or the focused textarea
  // is replaced before a single key reaches it.
  const CARD_CONTROL_SELECTOR =
    'button, a, input, select, textarea, label, [contenteditable=""], [contenteditable="true"]'
  list.addEventListener('click', (event) => {
    const target = event.target instanceof Element ? event.target : null
    const card = target?.closest('.rp-card') ?? null
    if (!card || target.closest(CARD_CONTROL_SELECTOR)) return
    actions.select(card.dataset.id)
  })

  return {
    refresh: render,
    scrollToSelected() {
      const card = list.querySelector(`.rp-card[data-id="${state.selectedId}"]`)
      card?.scrollIntoView({ block: 'nearest' })
    }
  }
}