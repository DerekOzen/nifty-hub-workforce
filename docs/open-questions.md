# Open questions for the Nifty Hub (server) side

Sent to Base44 on 3 Dec 2026. The agent currently uses the defaults below; each one is isolated so
it is a small change once answered.

| # | Question | What the agent does today |
|---|---|---|
| 1 | Shape of a non-empty `working_hours` entry | Accepts `day`/`days` (names, or numbers with 0 = Sunday) plus `start`/`end` (`HH:MM`), windows crossing midnight. Unreadable entries are logged and ignored. |
| 2 | Is `excluded_applications` matched on display name or exe? Subdomains in `excluded_domains`? | Matches either, case-insensitive; domain rules also cover subdomains. |
| 3 | `kind` values and fields for idle and switch events; is `occurred_at` the start or end? | Sends `idle` and `switch` kinds (switch has `duration_seconds: 0`); `occurred_at` is the segment start. |
| 4 | Does `events` say which `event_id`s were rejected? | Uses `rejected_ids` if present; otherwise resends the batch (server de-dupes by id) and gives up on a row after 5 tries. |
| 5 | Clock-on while offline: does `session_start` accept a client `started_at`? Can events/screenshots arrive after `session_end`? | Sends `started_at` only when the start is delivered more than 60 s late. Always uploads a session's events and screenshots before its `session_end`. |
| 6 | Does `session_end` accept a client `ended_at`? | Sends `ended_at` only when delivered more than 60 s late (after shutdown, sleep or offline). |
| 7 | Breaks: heartbeat `state: "break"` only, or a separate action? | Heartbeat state only. |
| 8 | Allowed `work_location` values; should the agent ask? | Always sends `office` (the only value in the brief). |
| 9 | Does `policy` say whether this employee already accepted the current version? | Uses an `acknowledged` field if present; otherwise remembers the accepted version locally. |
| 10 | Can a heartbeat reply signal anything besides `server_time`? | Only `server_time` is used. Policy is re-pulled hourly and at every clock-on. |
| 11 | Max request body size and rate limits | Screenshots are at most 4 MB (about 5.4 MB as base64); one upload at a time. |
| 12 | Unenrol on uninstall? Update notification? | Neither; uninstall only cleans the PC. |
| 13 | How to get test codes, revoke a device, produce an expired code | Needed for acceptance tests 1 and the 401 path. |
| 14 | Is a client `screenshot_id` accepted for de-duplication? | Sent with every screenshot (ignored if unsupported). Without it, a retry after a lost reply could duplicate one screenshot. |
| 15 | Is a heartbeat delta larger than the interval accepted (time worked offline)? | Yes, assumed: offline time is delivered in the first heartbeat after reconnecting. |

## Behaviour choices worth confirming

- **Lock screen** keeps the session open and counts as idle (there is no `lock` end reason).
  Sleep, shutdown and sign-out clock off; after sleep the agent clocks back on at the next unlock.
- **Admin pause** (`monitoring_enabled: false`) clocks off with `policy_paused` and blocks clock-on;
  the agent clocks back on automatically when monitoring is re-enabled.
- **Quit without clocking off** leaves the session open; if the app starts again within 10 minutes
  it continues, otherwise it closes that session with reason `error` at the last time it was running.
