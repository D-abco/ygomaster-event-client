use std::{
    path::Path,
    process::{Child, Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use std::path::PathBuf;

/// How long to watch a new client for an immediate failure.
const STARTUP_WATCH: Duration = Duration::from_secs(8);

/// Starts the client and waits briefly to catch it dying on startup.
/// Blocks, so never call this on the UI thread.
pub fn launch_client(game_path: &Path, steam_root: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let _ = steam_root;
        windows_command(game_path)?
    };

    #[cfg(target_os = "linux")]
    let mut command = linux_command(game_path, steam_root)?;

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let child = command
            .spawn()
            .map_err(|error| format!("Could not launch YgoMaster: {error}"))?;

        watch_startup(child, STARTUP_WATCH, |status| {
            crate::log::write(&format!("YgoMaster closed ({status})."));
        })
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (game_path, steam_root);

        Err("This operating system is not supported.".to_owned())
    }
}

/// `on_exit` runs if the client closes after the watch has ended.
fn watch_startup(mut child: Child, limit: Duration, on_exit: fn(ExitStatus)) -> Result<(), String> {
    let deadline = Instant::now() + limit;

    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return startup_result(status),
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(error) => return Err(format!("Could not monitor YgoMaster: {error}")),
        }
    }

    // Collect the exit status eventually so no zombie process is left behind.
    thread::spawn(move || {
        if let Ok(status) = child.wait() {
            on_exit(status);
        }
    });

    Ok(())
}

fn startup_result(status: ExitStatus) -> Result<(), String> {
    if status.success() {
        Ok(())
    } else {
        Err(format!("YgoMaster closed during startup ({status})."))
    }
}

#[cfg(target_os = "windows")]
fn windows_command(game_path: &Path) -> Result<Command, String> {
    let ygo_master = game_path.join("YgoMaster");
    let executable = ygo_master.join("YgoMasterClient.exe");

    if !executable.is_file() {
        return Err("YgoMasterClient.exe was not found.".to_owned());
    }

    let mut command = Command::new(executable);
    command.current_dir(ygo_master);

    Ok(command)
}

#[cfg(target_os = "linux")]
fn linux_command(game_path: &Path, steam_root: &Path) -> Result<Command, String> {
    let ygo_master = game_path.join("YgoMaster");
    let mono_run = ygo_master.join("MonoRun.exe");

    if !mono_run.is_file() {
        return Err("MonoRun.exe was not found.".to_owned());
    }

    if !ygo_master.join("YgoMasterClient.exe").is_file() {
        return Err("YgoMasterClient.exe was not found.".to_owned());
    }

    if !ygo_master.join("mono").is_dir() {
        return Err("The YgoMaster Linux runtime is missing.".to_owned());
    }

    let proton = find_proton(steam_root)?;
    crate::log::write(&format!("Using {}", proton.display()));

    let compat_data = crate::client::data_dir()?.join("compatdata-linux");

    std::fs::create_dir_all(&compat_data).map_err(|error| {
        format!(
            "Could not create Proton prefix {}: {error}",
            compat_data.display()
        )
    })?;

    let mut command = Command::new(proton);

    command
        .arg("run")
        .arg(mono_run)
        .arg("YgoMasterClient.exe")
        .current_dir(ygo_master)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam_root)
        .env("STEAM_COMPAT_DATA_PATH", compat_data);

    // Not done on Windows, where YgoMaster has its own optional console.
    if let Ok(log) = crate::log::client_log_path()
        .and_then(|path| std::fs::File::create(path).map_err(|error| error.to_string()))
        && let Ok(copy) = log.try_clone()
    {
        command.stdout(log).stderr(copy);
    }

    Ok(command)
}

#[cfg(target_os = "linux")]
fn find_proton(steam_root: &Path) -> Result<PathBuf, String> {
    // Proton is an ordinary Steam app, so it can be in any library folder.
    let mut libraries = steamlocate::SteamDir::from_dir(steam_root)
        .and_then(|steam| steam.library_paths())
        .unwrap_or_default();

    libraries.push(steam_root.to_owned());

    let mut parents: Vec<_> = libraries
        .iter()
        .map(|library| library.join("steamapps").join("common"))
        .collect();

    parents.push(steam_root.join("compatibilitytools.d"));

    parents
        .iter()
        .filter_map(|parent| std::fs::read_dir(parent).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|entry| entry.path().join("proton").is_file())
        .max_by_key(|entry| proton_rank(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path().join("proton"))
        .ok_or_else(|| {
            "No Proton installation was found. Install Proton through Steam first.".to_owned()
        })
}

/// Orders Proton builds: numbered Valve releases, then Experimental, then
/// everything else, newest first within each. Experimental changes without
/// notice, and a bleeding-edge build of it has crashed on the title screen.
#[cfg(target_os = "linux")]
fn proton_rank(name: &str) -> (u8, Vec<u32>) {
    let version = crate::manifest::version_numbers(name);

    let tier = if name.starts_with("Proton ") && !version.is_empty() {
        2
    } else if name.to_ascii_lowercase().contains("experimental") {
        1
    } else {
        0
    };

    (tier, version)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::installer::WorkDirectory;

    fn add_proton(parent: &Path, name: &str) -> PathBuf {
        let path = parent.join(name).join("proton");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        path
    }

    #[test]
    fn proton_is_found_in_other_libraries_and_ordered_numerically() {
        let root = WorkDirectory::create().unwrap();
        let steam = root.path.join("steam");
        let other = root.path.join("other");

        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        std::fs::write(
            steam.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\"0\"\n{{\n\"path\" \"{}\"\n}}\n\"1\"\n{{\n\"path\" \"{}\"\n}}\n}}\n",
                steam.display(),
                other.display()
            ),
        )
        .unwrap();

        assert!(find_proton(&steam).is_err());

        let ge = add_proton(&steam.join("compatibilitytools.d"), "GE-Proton11-1");
        assert_eq!(find_proton(&steam).unwrap(), ge);

        let experimental = add_proton(&other.join("steamapps/common"), "Proton - Experimental");
        assert_eq!(find_proton(&steam).unwrap(), experimental);

        // Stable releases win, even when they are older.
        add_proton(&steam.join("steamapps/common"), "Proton 9.0 (Beta)");
        let ten = add_proton(&other.join("steamapps/common"), "Proton 10.0");
        add_proton(&other.join("steamapps/common"), "Proton Hotfix");
        assert_eq!(find_proton(&steam).unwrap(), ten);
    }

    /// Prints what Play would use on this computer.
    #[test]
    #[ignore = "needs an installed Steam"]
    fn finds_the_installed_proton() {
        let steam = steamlocate::locate().unwrap();
        println!("Proton: {}", find_proton(steam.path()).unwrap().display());
    }

    #[test]
    fn startup_failures_are_reported() {
        let run = |script: &str| {
            let child = Command::new("sh").args(["-c", script]).spawn().unwrap();
            watch_startup(child, Duration::from_millis(400), |_| {})
        };

        assert!(run("exit 3").is_err());
        assert!(run("exit 0").is_ok());
        assert!(run("sleep 1").is_ok());
    }
}
