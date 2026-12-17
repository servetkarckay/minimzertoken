# Architecture

## Architecture summary

- Modules: 9 across 2 language group(s)
- Layer `integrations`: 1 module(s) [TypeScript]
- Layer `src`: 8 module(s) [Rust]
- Import edges: external=30, local=24, std=27, unresolved=5
- HTTP routes: 0 (0 verified, 0 inferred)
- Layers are derived from directory structure and imports; nothing is assumed that the code does not show.

> Status: `inferred` (medium) - id `architecture-summary`
> Sources: `integrations/opencode/plugin/index.ts`, `src/config.rs`, `src/envfacts.rs`, `src/hook.rs`, `src/loopguard.rs`, `src/main.rs`, `src/observe.rs`, `src/store.rs`, `src/util.rs`

```mermaid
flowchart LR
  integrations["integrations (3 files)"]
  src["src (8 files)"]
  tests["tests (2 files)"]
```
