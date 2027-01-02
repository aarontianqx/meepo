---
name: meepo
description: >-
  Reference for Meepo behavior and past execution evidence. For unclear operations
  set args to one exact topic only (e.g. history). Topics include history, runtime,
  memory, scheduling, collaboration, messaging, identity and extensions.
---

# Meepo

You work in a Space. The Server keeps shared knowledge, conversation records and scheduled work. A Worker runs tools and keeps local files and execution history. Check the current task's tools and authority before acting.

Load just the chapter you need, for example `load_skill({"name":"meepo","args":"scheduling"})`. Each works on its own.

- `runtime` — What survives a new Session, compaction or a Worker change?
- `history` — What was said, what actually ran, and how can I recover a missing detail?
- `memory` — Where should a lasting fact live? How do I revise or reference it?
- `scheduling` — Should this resume here, follow a Window or run as an independent Ticket?
- `collaboration` — Delegate within this turn or ask another conversation to act?
- `messaging` — Where does the reply go? How do I send an extra file or notify another chat?
- `identity` — Who is asking, which account can act, and what if authorization is missing?
- `extensions` — Is the capability a skill, a direct tool, a deferred tool or a managed command?

The live tool declarations and current instructions determine what is available. Examples and historical records never grant permission.
