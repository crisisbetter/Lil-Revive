# Adding a game

An adapter implements `GameAdapter` in `crates/revive-core/src/adapters`. Every method except `id` and `matches` has a default, so start small. `stardew.rs` is a good model for folder-based mods, `sims4.rs` for file-based ones.

1. Create `adapters/mygame.rs` and add it to `select` in `adapters/mod.rs`.
2. `matches`: recognise the game by name, store id or a characteristic file.
3. `user_dirs`, `main_exe`, `process_names`, `init_secs`: where its data is and how a healthy start looks. Without `process_names`, any program in the install folder counts as the game.
4. `diagnose`: return `Evidence`. State only what was observed, with the files concerned. It must not change anything.
5. `hypotheses`: turn evidence codes into causes with an action; `from_evidence` covers the usual case.
6. `mod_units`: list what can be switched off by moving it, with `requires` for dependencies. This enables the search for a faulty mod.
7. `is_regenerable`: only files the game certainly rebuilds. `ClearCache` is refused for anything else.

Then add a faulty folder to `tests/diagnosis.rs` and assert the evidence codes.
