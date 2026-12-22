// One textarea, one live composition. Never reconstruct a canceled commit
// from the preedit value left in the DOM.
export function createRdpIme(
  enabled: () => boolean,
  send: (text: string) => void,
  defer: (commit: () => void) => void = commit => { setTimeout(commit, 0) },
) {
  let composing = false
  let interrupted = false
  let pending: { text: string } | undefined

  function reset() {
    interrupted ||= composing || !!pending
    composing = false
    pending = undefined
  }

  function publish(text: string) {
    let chunk = ""
    for (const char of text) {
      if (chunk.length + char.length > 1000) {
        if (!enabled()) return
        send(chunk)
        chunk = ""
      }
      chunk += char
    }
    if (chunk && enabled()) send(chunk)
  }

  function flush() {
    const current = pending
    pending = undefined
    if (current) publish(current.text)
  }

  // A new keystroke or composition can legitimately repeat the same text.
  function nextEdit() {
    if (composing || !enabled()) return
    flush()
    interrupted = false
  }

  function start() {
    if (!enabled()) { reset(); interrupted = true; return }
    nextEdit()
    composing = true
  }

  function end(text: string) {
    const accepted = composing && enabled() && !!text
    composing = false
    // An orphan end (including after reset) or a cancellation may still
    // produce an unmarked insertText. Require a fresh edit boundary.
    interrupted = !accepted
    if (!accepted) return
    const current = { text }
    pending = current
    // A blur may itself finish preedit. Give blur/reset a chance to revoke
    // this commit, even if the browser never emits a non-composing input.
    defer(() => { if (pending === current) flush() })
  }

  function input(text: string, isComposing: boolean, type: string) {
    if (!enabled()) { reset(); return }
    if (composing || isComposing || type === "insertFromComposition" || type === "insertCompositionText") return
    if (interrupted || !text) return
    // Only the pending composition can have an unmarked final input.
    // Do not retain a last-sent string across independent edits.
    if (text === pending?.text) return
    nextEdit()
    publish(text)
  }

  return { start, end, input, nextEdit, reset, get composing() { return composing } }
}
