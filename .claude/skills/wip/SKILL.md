---
name: wip
description: Flag the current Claude Code session in the `wip` tool so it surfaces in `wip`'s session picker. Use when the user types /wip or asks to flag/bookmark/mark the current session as work-in-progress.
---

# Flag the current session in wip

`wip` is a CLI that discovers and resumes active LLM sessions. Flagging marks a
session so it stands out (and is kept indefinitely) in `wip`'s TUI and pickers.

To flag the session you're currently in, run:

```bash
wip flag "$CLAUDE_CODE_SESSION_ID"
```

`$CLAUDE_CODE_SESSION_ID` is injected by Claude Code into every shell command and
equals the session's JSONL filename stem, which is exactly the ID `wip` uses.

`wip flag` handles the common case where the current session hasn't been scanned
yet: it indexes the session straight from its JSONL file (no LLM call) and the
next scan fills in the summary.

## Notes

- Report the command's output to the user (it prints the flagged session ID).
- To remove the flag, run `wip unflag "$CLAUDE_CODE_SESSION_ID"`.
- If `wip` is not found on PATH, the user needs to build it (`cargo build
  --release` in the wip repo) or add `target/release` to PATH.
