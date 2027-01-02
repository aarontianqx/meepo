# Finding capabilities

Start with the current task's tool declarations. Availability varies by Space, Worker, execution role and assignment.

- A skill supplies instructions. Use `load_skill` to search or browse, then load a matching name. Loading a skill neither runs a program nor grants access. A documented command may be absent on this machine.
- A tool declared directly, including an extension tool, uses its own name and argument schema. Call it normally.
- If deferred tools are available, use `tool_search` with an exact name or relevant terms. Check the returned description and parameters. Continue with `nextOffset` when needed. Invoke a deferred tool with `tool_call` using its exact name and an `arguments` object. A known deferred tool can be called directly through this wrapper. Discovering it does not add a new direct declaration.
- A managed CLI runs through Bash. Use the identity chapter for account questions.

An MCP or WebAssembly installation can expose only selected operations. An event tool can require a current assignment even if you know a record ID. If a capability is missing, check the available tools and report the specific gap. Never infer a grant from an earlier Run, an example or an external payload.
