# AgentUsage

Quota left on Antigravity, Claude, Codex, Grok Build, and OpenCode Go, on one screen. Several Claude accounts show side by side.

<img src="docs/demo-light.png" alt="AgentUsage, light theme" width="49%"> <img src="docs/demo-dark.png" alt="AgentUsage, dark theme" width="49%">

## Install

Windows x64: run the `-windows-x64.exe` from [Releases](https://github.com/toshiotomikawa/AgentUsage/releases/latest). No installer, no API keys. Unsigned: verify it with `SHA256SUMS.txt`, or ask your coding agent to check the checksum. Updates from the menu.

## Colors

Bars show % left and time to reset. The tick is even pace.

- <img src="docs/bar-green.svg" width="48" height="8" alt=""> On pace
- <img src="docs/bar-yellow.svg" width="48" height="8" alt=""> Spending fast or running low
- <img src="docs/bar-red.svg" width="48" height="8" alt=""> Under 10% left
- <img src="docs/bar-gray.svg" width="48" height="8" alt=""> Exhausted until reset

## Data

Logins are read locally and sent only to their vendor, over HTTPS. Claude goes through the official `claude` program and its sign-in is never read.

| Agent | Login | Query |
| --- | --- | --- |
| Antigravity | `agy` session | `agy -p /usage` |
| Claude | `~/.claude`, `~/.claude-*` | `claude -p /usage` |
| Codex | `~/.codex/auth.json` | `chatgpt.com/backend-api/wham/usage` |
| Grok Build | `%APPDATA%/Cursor/auth.json` | `api2.cursor.sh` |
| OpenCode Go | `~/.local/share/opencode` | `opencode.ai/zen/go/v1/usage` |

## Config

Optional, `%APPDATA%\agent-usage\config.toml`:

```toml
claude_dirs = ["C:/Users/you/.claude-work"]  # extra Claude accounts
antigravity = false                           # skip Antigravity
antigravity_secs = 60                         # Antigravity interval, minimum 30
refresh_secs = 20                             # minimum 15
share_port = 47321                            # read-only snapshot on 127.0.0.1
```

Menu > Settings > **Refresh interval** (Auto, 2, 5, 10, 15 or 20 min) is how often Claude is read: Auto is every 12 min (every 4 while less than 20% of the 5-hour quota is left), so 15 and 20 are slower, and 2 min is the floor, as Anthropic rate-limits frequent usage checks. It changes Claude only; Antigravity follows `antigravity_secs` (60 s by default, 30 minimum) and the others follow `refresh_secs`.

Menu > Settings > **Streamer mode** (off by default) names accounts "Account 1", "Account 2" instead of their email, name or folder, so the window can be streamed or captured.

Menu > Settings > **Usage log** (off by default) appends each change in a window to `%LOCALAPPDATA%\agent-usage\usage-log.jsonl`.

## Build

```bash
cargo run --release   # add -- --demo for sample data
```

## License

MIT
