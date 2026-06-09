# Known issues / deferred

These came out of the adversarial review. The criticals and majors are fixed
(see the "Review fixes" commit); the items below were judged lower-priority and
deferred deliberately. Recorded here so nothing is silently dropped.

## Behavioral / design

- **Subagents run with `AutoApprove`.** A subagent (e.g. `SupervisedSubagent`'s
  worker, which may mutate files) does not re-prompt the user per tool call —
  the parent's approval of `spawn_agent` is the consent boundary. This is the
  documented design, but it means delegating to a mutating strategy grants it
  unattended write/exec for its task. If you need per-call approval inside
  subagents, give the child an interactive `PermissionPolicy` in your strategy.

- **Cancel racing the very end of a turn is reported as `Completed`.** If
  `Cancel` arrives after the last stream item but before the turn-end check (or
  during a `Stay`-returning mode hook), the work already finished, so the turn
  ends `Completed` rather than funnelling through `finish_cancelled`. No
  transcript corruption — just a cosmetically "missed" cancel.

- **`ContextPolicy.fit` only elides `Tool` messages.** A conversation made
  over-budget purely by long assistant/user turns (no large tool outputs to
  drop) is still sent as-is by `fit` itself. Auto-compaction (default: at 70%
  of `context_window`, older messages are replaced by a model-written summary)
  now handles that case first; `fit` elision remains the backstop when
  summarization fails or is disabled (`compact_at = 0`).

- **Compaction trusts the model's own summary.** The `/compact` + auto-compact
  summary is written by the same small model; a bad summary loses detail the
  protected tail doesn't cover. `protect_last_messages` bounds the blast
  radius, and the render transcript keeps the full history for the human.

## Provider / embedding

- **Embedding double-system-message.** The provider always sends the rendered
  system prompt as the first message; if an embedder *also* puts a
  `Message::System` in the transcript, the request carries two system messages.
  The bundled loop never does this (system lives in `req.system`), so it only
  affects custom embedders — keep system content out of the message list.

## TUI

- **`try_init` partial failure.** The terminal guard is installed after
  `ratatui::try_init()` returns. If raw mode is enabled but entering the
  alternate screen then fails, the terminal can be left in raw mode. Rare
  (only on a broken TTY); a `reset` fixes it.

- **Wide glyphs (CJK / emoji) can clip.** Transcript wrapping counts characters,
  not display columns, so double-width glyphs may overflow the right edge.
  Cosmetic.

- **Redraw on every event + idle tick.** The render loop redraws per event and
  ~8×/sec on the spinner tick, re-wrapping the full transcript each time. Fine
  for normal sessions; a flood of `ToolCallProgress` (very chatty bash) could be
  made smoother with draw coalescing.

## Fixed in the review pass (for reference)

The refresh hook firing on `cargo build`/`test`/`check`, and the teardown order
(search index shut down before the agent) were both raised here and have been
fixed. `edit_file` mismatches on CRLF files are also fixed: a unique
CRLF/LF-normalized match is applied, preserving the file's dominant line
ending.
