# Requester and accounts

Use `meepo identity` in the task shell for the current requester and Space role. Background work may have no human sender. A message author, a quoted name, a task owner and the account used by a command can differ. Check the actual delegation before acting.

Run managed commands normally. For account questions use `meepo auth status [PROVIDER|COMMAND]`. This shows current bindings and, when configured, application availability. It cannot confirm upstream resource access. Respect the requested identity. Use the command's identity option where supported. Leave login to Meepo. Never inspect or copy credentials, process environments or configuration to recover access.

- On `AUTH_REQUIRED`, do not retry, change accounts or bypass the managed command. If the missing grant blocks an interactive request, the main agent calls `meepo auth wait PROVIDER` once before ending the turn. Explain what is complete and what remains. Promise automatic continuation only when confirmed.
- For background work report the missing grant. For upstream denials explain the affected operation. Check existing effects before continuing after authorization.
- Only for an explicitly authorized custom program with the executor enabled, use `meepo auth exec PROVIDER -- PROGRAM [ARG...]`.

The Worker supplies the CLI in the current task shell. Its execution identity expires with the Run. Never save that environment for a later task.
