# Architecture

```
ui (React) ── events, answers ── src-tauri ──┐
                              revive-cli ────┤
                                             v
                                   orchestrator (Engine)
   discovery -> indexer -> diagnostics -> reason -> exec -> verify
                          (integrity, crash,       |  |
                           sysdiag, mods,       policy backup
                           adapters)
                                   ai (optional suggestions)
```

`revive-core` contains everything except the interface. A front end implements the `Ui` trait: `emit` shows an event, `ask` blocks until the owner answers.

| Module | Job |
| --- | --- |
| `discovery`, `indexer` | Find games; map one game's folders (metadata only) |
| `integrity` | Compare with Steam manifests; check programs and DLL imports |
| `crash` | Reduce dumps, event log, WER and game logs to comparable signatures |
| `sysdiag` | Hardware, drivers, memory, runtimes |
| `mods`, `adapters` | Package formats; knowledge about specific games |
| `reason` | Turn evidence into ranked hypotheses with repair actions |
| `exec` | The only code that changes game files; accepts typed actions only |
| `backup` | Journal, rollback, recovery after a crash |
| `verify` | Start the game, watch it, report what happened |
| `isolation` | Delta debugging over sets of mods |
| `ai` | Provider interface, Claude provider, agent with read-only tools |
| `security` | Consent, path rules, redaction |
| `orchestrator`, `db`, `report`, `app` | The loop, SQLite storage, reports, front-end entry point |

## The repair loop

1. Start the game unchanged. This baseline decides what has to be fixed. If the game starts, the owner says what fails during play.
2. Take the hypothesis with the best confidence for its cost and risk. Set a checkpoint and apply its action.
3. Start the game again and compare:
   - it runs longer than the failure took: passed, repeat until three passes;
   - the same failure: roll back, lower the hypothesis, continue;
   - a different, later failure: keep the repair and work on the new failure;
   - anything else: roll back.
4. If nothing is left to try, say so and list what blocks progress.

A crash "signature" is exception, module and offset. Two signatures with nothing in common to compare count as unknown, not as equal.

## Undo journal

For each change `backup` writes an intent, flushes it, makes the change, then marks it done. After a power cut, both states can be recognised and undone. Rollback refuses to overwrite a file the owner has changed since; it keeps both versions.

## Tests

- `cargo test -p revive-core`: parsers, policy, rollback, isolation, adapters on faulty folders, the AI limits (with a scripted model and with the SDK's mock transport).
- `tests/e2e_windows.rs`: the complete loop on a real Windows process.
