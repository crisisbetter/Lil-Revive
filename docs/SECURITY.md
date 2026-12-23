# Security and privacy

## What REVIVE may change

All changes go through `exec`, which accepts a fixed list of actions (`ActionKind`): move files aside, move a file, write a default file, change one setting or line, remove a compatibility flag, open a launcher's verify link, switch mods for a test. There is no action that runs a command, deletes a file or downloads a program.

- Paths must lie in the game's install or user folder, after resolving links and junctions.
- Program files, anti-cheat and DRM components are refused. So are whole folders such as `Saves` and `Mods`.
- Anything that touches a saved game needs its own approval, as does launcher repair.
- REVIVE does not raise its own rights. If Windows denies access, it says so.
- Advice shown to the owner is checked too: texts that suggest disabling protection, running commands or following a link are refused.

## What it reads

It asks before the first scan; Settings withdraws the permission. It reads launcher records, game folders, crash reports and hardware details. Browser profiles, credential stores, mail, messengers, wallets and password managers are never entered.

## What leaves the computer

Nothing, unless you add an API key and agree to send. Then the case summary goes to Anthropic, along with files of this game that the model asks to read. Before sending:

- folder paths become aliases such as `{user_data}`;
- account and computer names, e-mail and IP addresses, Steam IDs, product keys, tokens and passwords are removed.

Pattern-based redaction can miss something unusual, which is why the preview is shown.

The key is stored in Windows Credential Manager and is never passed back to the window.

## Why the AI cannot take over

File contents, names and logs are untrusted and could contain instructions. The limits therefore do not depend on the model behaving well:

- it has four tools: list files, read text, inspect a package, propose a cause;
- the first three work only inside this game's folders;
- a proposal must cite existing evidence and pass the same checks as REVIVE's own rules;
- approval, backup, testing and rollback are the same for every proposal.

The window itself has no file, shell or network access; it can only call the commands listed in `src-tauri/capabilities/main.json`.
