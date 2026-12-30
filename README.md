# YgoLauncher

Sets up [YgoMaster](https://github.com/pixeltris/YgoMaster) and connects Master
Duel players to the private server. Runs on Windows and Linux.

## Building

Needs Rust 1.95 or newer. The Windows build from Linux also needs `mingw-w64`
and `rustup target add x86_64-pc-windows-gnu`.

```bash
cd rust-client
cargo test
cargo build --release
cargo build --release --target x86_64-pc-windows-gnu
```

Two more tests need a network connection and an installed game:

```bash
YGO_GAME_PATH="/path/to/Yu-Gi-Oh!  Master Duel" cargo test -- --ignored
```

## Server manifest

The launcher reads `https://jabco.page/ygo/launcher.json` on every refresh.
Start from [server/launcher.json](server/launcher.json). Every field is
optional, and without the file the launcher installs the latest YgoMaster.

| Field | Effect |
| --- | --- |
| `ygomaster_version` | Release tag that Set Up, Update and Repair install, such as `v1.81`. Players on another version are asked to update. |
| `event` | Bold line at the top of the window. |
| `news` | Text below it. Up to 500 characters. |
| `launcher.version`, `launcher.url` | Offers a download when the version is newer than the player's launcher. The URL must be `https://`. |

When you update the server's YgoMaster, change `ygomaster_version` with it.

To try a manifest before publishing it, use a debug build:

```bash
YGOLAUNCHER_MANIFEST_URL=http://localhost:8000/launcher.json cargo run
```

## Releasing

1. Set `version` in `rust-client/Cargo.toml` and commit.
2. Push a matching tag, such as `v0.2.0`. GitHub Actions creates a draft release.
3. Check and publish the draft, then update `launcher` in the manifest.

## Files on a player's computer

In `%LOCALAPPDATA%\YgoLauncher` or `~/.local/share/YgoLauncher`:

- `multiplayer-token.txt`, `multiplayer-token-sandbox.txt`: the player's Draft
  and Sandbox identities. Losing them means losing progress, unless the player
  saved a recovery code.
- `launcher.log`, `client.log` (Linux only): used by **Copy diagnostics**, which
  removes identities and the home folder path.

In the game folder, `.ygolauncher-backup`, `-2` and `-3` hold the three previous
installations. Repair keeps the player's settings, added files and local decks,
but resets any release files they edited. Those are still in the backup.
