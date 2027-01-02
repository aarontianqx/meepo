# Scheduling and independent work

First decide where the next execution needs to happen. Schedule only requested work.

- Continue this Session later with `schedule_followup`. Default `scope:"session"` ends when the Session closes. Use `scope:"window"` to follow the current Window across resets. Give a self-contained instruction in case the next Session is new.
- For an independent job use `create_background_task`. Each attempt starts fresh and may use a different Worker. Include the objective, required inputs, allowed actions and reporting condition. Use `timing:{"kind":"now"}` for an immediate Ticket. Future or repeating work returns a schedule ID and creates a fresh Ticket on each accepted trigger.
- For help within this Run use `spawn_agent`. For an existing coordinator in another Window use `session_send`. Neither creates a recurring rule.

Use `after` with seconds or `at` with an ISO timestamp and offset for one occurrence. Use `interval` with seconds or `cron` with five fields and the intended time zone for repetition. Verify the returned time, lifetime and destination.

This `schedule_followup` example checks a release each weekday. Specify the actual release and dashboard in the instruction.

```json
{"scope":"window","instruction":"Check the release dashboard. Report only new regressions or missing coverage.","timing":{"kind":"cron","expression":"0 9 * * 1-5","timezone":"UTC"},"notification":"when_needed"}
```

A notification condition controls reporting. Use `endAt` or `maxFires` to limit repetitions. Busy policies queue (`wait`), skip (`if_idle`) or retain one pending wake (`coalesce`). For an existing rule check `schedule_list` first, then update, pause, resume or delete by schedule ID. Changing a rule leaves already created work intact.
