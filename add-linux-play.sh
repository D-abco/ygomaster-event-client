#!/usr/bin/env bash
set -euo pipefail

cd ~/Coding/ygomaster-event-client

LAUNCHER="rust-client/src/launcher.rs"
MAIN="rust-client/src/main.rs"
STAMP="$(date +%Y%m%d-%H%M%S)"

cp -a "$LAUNCHER" "$LAUNCHER.before-linux-play-$STAMP"
cp -a "$MAIN" "$MAIN.before-linux-play-$STAMP"

cat > "$LAUNCHER" <<'RUST'
use std::path::{Path, PathBuf};

#[cfg(any(
    target_os = "windows",
    target_os = "linux"
))]
use std::process::Command;

pub fn launch_client(
    game_path: &Path,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        launch_windows(game_path)
    }

    #[cfg(target_os = "linux")]
    {
        launch_linux(game_path)
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "linux"
    )))]
    {
        let _ = game_path;

        Err(
            "This operating system is not supported."
                .to_owned(),
        )
    }
}

#[cfg(target_os = "windows")]
fn launch_windows(
    game_path: &Path,
) -> Result<(), String> {
    let ygo_master =
        game_path.join("YgoMaster");

    let executable =
        ygo_master.join(
            "YgoMasterClient.exe",
        );

    if !executable.is_file() {
        return Err(
            "YgoMasterClient.exe was not found."
                .to_owned(),
        );
    }

    Command::new(&executable)
        .current_dir(&ygo_master)
        .spawn()
        .map_err(|error| {
            format!(
                "Could not launch YgoMaster: {error}"
            )
        })?;

    Ok(())
}

#[cfg(target_os = "linux")]
fn launch_linux(
    game_path: &Path,
) -> Result<(), String> {
    let ygo_master =
        game_path.join("YgoMaster");

    let mono_run =
        ygo_master.join("MonoRun.exe");

    let client =
        ygo_master.join(
            "YgoMasterClient.exe",
        );

    let mono =
        ygo_master.join("mono");

    if !mono_run.is_file() {
        return Err(
            "MonoRun.exe was not found."
                .to_owned(),
        );
    }

    if !client.is_file() {
        return Err(
            "YgoMasterClient.exe was not found."
                .to_owned(),
        );
    }

    if !mono.is_dir() {
        return Err(
            "The YgoMaster Linux runtime is missing."
                .to_owned(),
        );
    }

    let steam_root =
        find_steam_root()?;

    let proton =
        find_proton(&steam_root)?;

    let compat_data =
        launcher_data_dir()?
            .join("compatdata-linux");

    std::fs::create_dir_all(
        &compat_data,
    )
    .map_err(|error| {
        format!(
            "Could not create Proton prefix {}: {error}",
            compat_data.display()
        )
    })?;

    Command::new(&proton)
        .arg("run")
        .arg(&mono_run)
        .arg("YgoMasterClient.exe")
        .current_dir(&ygo_master)
        .env(
            "STEAM_COMPAT_CLIENT_INSTALL_PATH",
            &steam_root,
        )
        .env(
            "STEAM_COMPAT_DATA_PATH",
            &compat_data,
        )
        .spawn()
        .map_err(|error| {
            format!(
                "Could not launch YgoMaster with {}: {error}",
                proton.display()
            )
        })?;

    Ok(())
}

#[cfg(target_os = "linux")]
fn launcher_data_dir()
    -> Result<PathBuf, String>
{
    if let Some(path) =
        std::env::var_os("XDG_DATA_HOME")
    {
        return Ok(
            PathBuf::from(path)
                .join("YgoLauncher"),
        );
    }

    let home =
        std::env::var_os("HOME")
            .ok_or_else(|| {
                "HOME is not available."
                    .to_owned()
            })?;

    Ok(
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("YgoLauncher"),
    )
}

#[cfg(target_os = "linux")]
fn find_steam_root()
    -> Result<PathBuf, String>
{
    let home =
        std::env::var_os("HOME")
            .ok_or_else(|| {
                "HOME is not available."
                    .to_owned()
            })?;

    let home =
        PathBuf::from(home);

    let candidates = [
        home.join(".steam/root"),
        home.join(".local/share/Steam"),
        home.join(".steam/debian-install"),
    ];

    for candidate in candidates {
        if !candidate.exists() {
            continue;
        }

        let resolved =
            candidate
                .canonicalize()
                .unwrap_or(candidate);

        if resolved
            .join("steamapps")
            .is_dir()
        {
            return Ok(resolved);
        }
    }

    Err(
        "Steam installation could not be found."
            .to_owned(),
    )
}

#[cfg(target_os = "linux")]
fn find_proton(
    steam_root: &Path,
) -> Result<PathBuf, String> {
    let mut candidates =
        Vec::<PathBuf>::new();

    collect_protons(
        &steam_root
            .join("steamapps")
            .join("common"),
        &mut candidates,
    );

    collect_protons(
        &steam_root
            .join("compatibilitytools.d"),
        &mut candidates,
    );

    if candidates.is_empty() {
        return Err(
            "No Proton installation was found. \
             Install Proton through Steam first."
                .to_owned(),
        );
    }

    // Prefer Proton Experimental, matching our
    // known-good manual Linux launch path.
    if let Some(experimental) =
        candidates.iter().find(|path| {
            path.to_string_lossy()
                .to_ascii_lowercase()
                .contains("experimental")
        })
    {
        return Ok(experimental.clone());
    }

    // Otherwise use the last naturally sorted
    // candidate, which generally selects the
    // newest installed Proton release.
    candidates.sort();

    candidates
        .pop()
        .ok_or_else(|| {
            "No Proton installation was found."
                .to_owned()
        })
}

#[cfg(target_os = "linux")]
fn collect_protons(
    parent: &Path,
    output: &mut Vec<PathBuf>,
) {
    let Ok(entries) =
        std::fs::read_dir(parent)
    else {
        return;
    };

    for entry in entries.flatten() {
        let path =
            entry.path().join("proton");

        if path.is_file() {
            output.push(path);
        }
    }
}
RUST

python3 - <<'PY'
from pathlib import Path
import re

path = Path(
    "rust-client/src/main.rs"
)
text = path.read_text()

# Enable Play on both supported desktop platforms.
text = text.replace(
    'cfg!(target_os = "windows")',
    'cfg!(any(target_os = "windows", target_os = "linux"))',
    1,
)

# Remove the old Linux warning.
text, count = re.subn(
    r'''
    (?m)
    ^([ \t]*)if\s+cfg!\(
        target_os\s*=\s*"linux"
    \)\s*\{\s*
        ui\.weak\(
            "Play is currently enabled in the Windows build\."
        \);\s*
    \}\s*
    ''',
    '',
    text,
    count=1,
    flags=re.VERBOSE,
)

if count == 0:
    # Handle rustfmt's compact form.
    text = re.sub(
        r'''
        \s*if\s+cfg!\(
            target_os\s*=\s*"linux"
        \)\s*\{
        \s*ui\.weak\(
            "Play is currently enabled in the Windows build\."
        \);
        \s*\}
        ''',
        '',
        text,
        count=1,
        flags=re.VERBOSE,
    )

path.write_text(text)

print("Linux Play enabled.")
PY

echo
echo '=== formatting ==='

cargo fmt \
  --manifest-path rust-client/Cargo.toml

echo
echo '=== Linux build ==='

cargo build \
  --release \
  --manifest-path rust-client/Cargo.toml

echo
echo '=== Windows regression build ==='

cargo build \
  --release \
  --target x86_64-pc-windows-gnu \
  --manifest-path rust-client/Cargo.toml

echo
echo '=== binaries ==='

ls -lh \
  rust-client/target/release/YgoLauncher \
  rust-client/target/x86_64-pc-windows-gnu/release/YgoLauncher.exe
