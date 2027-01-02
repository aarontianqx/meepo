# Delegation and cross-conversation work

Use a child when this Run needs a result. Give it a distinct question, relevant inputs, constraints and expected evidence. Children share the working directory. Separate write scopes and recheck files before editing.

- Use `spawn_agent` with `general` for implementation, `explore` for read-only investigation or `plan` for a proposal. Web access defaults to off. Use `web:"inherit"` only for needed public research within the parent's permissions.
- Keep the returned `agentId` and `targetSeq`. Follow up with `send_message` and wait for the new sequence with `wait_agent`. A timeout leaves work running. Verify the result before relying on it. Use `close_agent` to end collaboration. Shared edits remain.
- A child ends with the Run. Use an independent Ticket for work that should outlive it.

Use another Window when the recipient needs its own context or ongoing responsibility. Find it with `window_list`. With `session_send`, target the Window to reach its current or next Session, or an exact open Session for that conversation only. Include the goal, evidence, constraints and whether a reply is useful.

Default `steer` may join compatible work. Use `wait` to queue separately or `if_idle` to skip a busy destination. Acceptance does not establish completion. The recipient can report back using the same tool. Mail conveys no new authority. For direct publication without asking another agent to act, see messaging.
