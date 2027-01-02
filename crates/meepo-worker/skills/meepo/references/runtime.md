# Runtime and continuity

A Space groups instructions, members, shared memory and available Workers. A Worker runs commands on its own machine. Start in the supplied working directory and check the actual repository and branch before changing files.

- A Window is a durable destination such as a chat, thread or internal workspace. Its current Session carries the conversation and working directory. A reset can replace that Session. Address the Window if the work should follow its replacement.
- A Run is one execution. Additional compatible input can arrive during a Run. Check the latest request and completed effects before continuing. A Session can resume after its agent is released from memory.
- Compaction refreshes the fixed prompt and retains a summary and recent context. Between compactions, current resource updates supersede older instructions. Recover exact earlier evidence with `meepo history search "phrase" --here`. Missing local records after a move do not prove an action never happened.
- A Ticket is an independent objective. Each attempt starts with a fresh directory and context on an eligible Worker. Pass durable inputs and verify previous effects before retrying.

Distinguish a long command from a later task. Use managed background Bash for a command you start now, keep it in the foreground of its shell and check its result with `process_output` when needed. Use the scheduling chapter for future checks. A local process, file or shell environment is not portable across Workers.
