# REVIVE

A Windows desktop app that finds out why a PC game fails, repairs it, and starts the game to check the repair.

- **TROUBLESHOOT** looks for the cause. It changes nothing.
- **FIX** repairs one cause at a time, starts the game after each repair, and undoes what did not help. Files that were proven damaged stay repaired even if the game has another problem too. While it runs, the button becomes **CANCEL**, which puts everything back.

Type a game name, with the problem if you know it: `sims 3 crashes on startup`.

## Install

Download `REVIVE-Setup.exe` from the [releases](https://github.com/crisisbetter/Lil-Revive/releases) and run it. [docs/TRY-IT.md](docs/TRY-IT.md) is a step-by-step guide for Sims 3 players. It installs for the current user and does not need administrator rights. If the Microsoft WebView2 runtime is missing (it is part of Windows 11), the installer downloads it from Microsoft. The build is not code-signed, so SmartScreen will warn about an unknown publisher.

`revive-cli.exe` offers the same operations on the command line. Run it without arguments for help.

## What it can do

| Area | Supported |
| --- | --- |
| Finding games | Steam, EA app, Epic, GOG, Ubisoft Connect, Xbox/Microsoft Store, uninstall entries, shortcuts, game folders on all drives, running games, folders you add |
| Specialised knowledge | The Sims 3 (detailed), The Sims 4 and Stardew Valley with SMAPI (basic) |
| Every other game | Crash dumps, Windows event log and error reports, missing DLLs, damaged or missing files, system checks, launch tests, launcher repair |
| File verification | Steam (hashes from Steam's own depot manifests). Elsewhere: signs of damage only, then the launcher's own repair |
| Mods | Damage, wrong game, duplicates, conflicts, script errors, dependencies, and an automatic search for the faulty mod or pair of mods |

## What a result means

| Level | Meaning |
| --- | --- |
| 0 | Untested |
| 1 | The process starts |
| 2 | The game initialises: its window responds for the whole start time |
| 3 | The situation that failed before now works |
| 4 | It works three times in a row |

A game that starts is never reported as fixed when the problem occurs during play. REVIVE then asks you to repeat what failed while it watches, and tells you if the result is unconfirmed.

## Undo

Every change is recorded before it is made. Mods, saves and settings are moved or copied, never deleted; files set aside are in `_REVIVE_Quarantine` beside the originals. **History** undoes any earlier repair. If the computer loses power during a repair, REVIVE offers to undo it at the next start.

## AI analysis (optional)

REVIVE works without AI. With an Anthropic API key (Settings), Claude also reviews the evidence and can suggest repairs. You see what would be sent and decide first. See [docs/SECURITY.md](docs/SECURITY.md).

The default model, `claude-opus-5-6`, requires 30-day data retention on the Anthropic account. If a safety classifier declines a request, Anthropic answers it with another Claude model (the server-side fallback is on).

## Known limits

- Mod-specific knowledge exists only for the three games above. Skyrim, Fallout 4, Minecraft and Cyberpunk 2077 are treated as "every other game", without mod isolation. [docs/ADAPTERS.md](docs/ADAPTERS.md) explains how to add one.
- Crash analysis names the failing module and offset, and lists modules seen on the stack. It has no symbols and does not unwind the call stack.
- Finding a mod that fails only during play needs you to repeat the problem several times.
- The Sims 3 takes about two minutes per test, so a search among many mods can take an hour.
- The EA app version of The Sims 3 opens its launcher for every test, and you have to press Play each time.
- On newer Intel processors REVIVE can prove that The Sims 3 needs a single processor core to start. It explains the workaround but does not automate it.
- Games that restart through a launcher can only be watched, not started silently; a sign-in or update prompt counts as "did not start".

## How far this version is tested

| Checked | Where |
| --- | --- |
| Diagnosis, repair loop, rollback | Windows Server 2025, on every push, with a test program in place of the game |
| Installer, window opening and closing, uninstaller | Windows Server 2025, on every push |
| Buttons, dialogs, settings and history | By hand, in a Linux build of the same code |
| AI requests, limits and redaction | Simulated answers; no call to the real API |
| **Not yet checked** | A real copy of any game; launchers and graphics cards on a real gaming PC |

Try it on your own PC with a game you can afford to experiment on before giving it to others.

## Development

```
crates/revive-core       engine: discovery, diagnosis, repair, tests, AI layer
crates/revive-cli        command line
crates/revive-testgame   a program that really crashes, freezes and exits, for tests
src-tauri                desktop shell
ui                       React interface
```

On Windows (Rust, Node 22, Visual Studio C++ tools, WebView2):

```bash
npm --prefix ui ci
npx --prefix ui tauri build
```

From Linux (`mingw-w64`, `nsis`, Rust target `x86_64-pc-windows-gnu`):

```bash
scripts/build-windows.sh
```

Tests:

```bash
cargo test -p revive-core
```

```bash
scripts/test-windows.sh
```

The second command runs the Windows binaries under Wine, including the end-to-end tests: a real process opens a window and really crashes, freezes or exits because of the content of its mod files, and REVIVE has to find and repair that. On Windows, `cargo build -p revive-testgame` followed by `cargo test -p revive-core -- --test-threads=1` runs the same tests. More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
