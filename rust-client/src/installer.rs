use crate::carryover::{self, VERSION_FILE};

use sha2::{Digest, Sha256};

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
    time::{SystemTime, UNIX_EPOCH},
};

const RELEASES_API: &str = "https://api.github.com/repos/pixeltris/YgoMaster/releases";

/// Newest first. Repairs rotate through these.
const BACKUPS: [&str; 3] = [
    ".ygolauncher-backup",
    ".ygolauncher-backup-2",
    ".ygolauncher-backup-3",
];

const LINUX_RUNTIME_URL: &str =
    "https://github.com/pixeltris/YgoMaster/releases/download/v1.50/YgoMaster-Linux-Data-v1.zip";

/// GitHub publishes no digest for this older asset, so it is pinned here.
const LINUX_RUNTIME_SHA256: &str =
    "292e2b91110f6217d5378925dd1c19ddc914c953da79b79dd029e997765ff647";

pub const USER_AGENT: &str = concat!("YgoLauncher/", env!("CARGO_PKG_VERSION"));

/// Covers the whole transfer, so it must leave room for slow connections.
const DOWNLOAD_TIMEOUT_SECONDS: u64 = 900;

struct Release {
    version: String,
    url: String,
    sha256: Option<String>,
}

/// Installs the given release tag, or the latest one.
pub fn install_or_repair<F>(
    game_path: &Path,
    version: Option<&str>,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(&str),
{
    validate_game(game_path)?;

    let work = WorkDirectory::create()?;

    let release_archive = work.path.join("ygomaster.zip");

    let release_extract = work.path.join("release");

    progress("Checking YgoMaster releases...");

    let release = find_release(version)?;

    progress(&format!("Downloading YgoMaster {}...", release.version));

    download(&release.url, &release_archive, release.sha256.as_deref())?;

    progress("Extracting YgoMaster...");

    extract_zip(&release_archive, &release_extract)?;

    let staged = release_extract.join("YgoMaster");

    validate_base_release(&staged)?;

    if cfg!(target_os = "linux") {
        let runtime_archive = work.path.join("linux-runtime.zip");

        let runtime_extract = work.path.join("linux-runtime");

        progress("Downloading Linux runtime...");

        download(
            LINUX_RUNTIME_URL,
            &runtime_archive,
            Some(LINUX_RUNTIME_SHA256),
        )?;

        progress("Extracting Linux runtime...");

        extract_zip(&runtime_archive, &runtime_extract)?;

        let runtime = runtime_extract.join("YgoMaster");

        if !runtime.is_dir() {
            return Err("Linux runtime archive did not contain YgoMaster.".to_owned());
        }

        progress("Merging Linux runtime...");

        copy_directory(&runtime, &staged)?;
    }

    validate_staged_installation(&staged)?;

    progress("Installing YgoMaster...");

    replace_installation(game_path, &staged, &release.version)?;

    progress("Validating installation...");

    validate_staged_installation(&game_path.join("YgoMaster"))?;

    progress("Installation complete.");

    Ok(())
}

fn find_release(version: Option<&str>) -> Result<Release, String> {
    let url = match version {
        Some(version) => format!("{RELEASES_API}/tags/{version}"),
        None => format!("{RELEASES_API}/latest"),
    };

    let response = minreq::get(url)
        .with_header("User-Agent", USER_AGENT)
        .with_header("Accept", "application/vnd.github+json")
        .with_timeout(30)
        .send()
        .map_err(|error| format!("Could not check YgoMaster releases: {error}"))?;

    if matches!(response.status_code, 403 | 429) {
        return Err(
            "GitHub is limiting requests from your network. Try again in an hour.".to_owned(),
        );
    }

    if let (404, Some(version)) = (response.status_code, version) {
        return Err(format!(
            "The server asks for YgoMaster {version}, which does not exist."
        ));
    }

    if !(200..300).contains(&response.status_code) {
        return Err(format!(
            "GitHub release check returned HTTP {} {}",
            response.status_code, response.reason_phrase,
        ));
    }

    let body = response
        .as_str()
        .map_err(|error| format!("GitHub returned invalid response data: {error}"))?;

    let release: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| format!("Could not parse GitHub release information: {error}"))?;

    let version = release
        .get("tag_name")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "GitHub release did not contain a tag name.".to_owned())?
        .to_owned();

    let expected_asset = format!("YgoMaster-{version}.zip");

    let assets = release
        .get("assets")
        .and_then(|value| value.as_array())
        .ok_or_else(|| "GitHub release did not contain any assets.".to_owned())?;

    let asset = assets
        .iter()
        .find(|asset| {
            asset.get("name").and_then(|value| value.as_str()) == Some(expected_asset.as_str())
        })
        .ok_or_else(|| format!("YgoMaster release {version} does not contain {expected_asset}."))?;

    let url = asset
        .get("url")
        .and_then(|value| value.as_str())
        .ok_or_else(|| format!("GitHub did not provide a download for {expected_asset}."))?
        .to_owned();

    let sha256 = asset
        .get("digest")
        .and_then(|value| value.as_str())
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map(str::to_owned);

    Ok(Release {
        version,
        url,
        sha256,
    })
}

fn download(url: &str, destination: &Path, sha256: Option<&str>) -> Result<(), String> {
    let mut response = minreq::get(url)
        .with_header("User-Agent", USER_AGENT)
        // Makes GitHub's asset API return the file instead of its metadata.
        .with_header("Accept", "application/octet-stream")
        .with_timeout(DOWNLOAD_TIMEOUT_SECONDS)
        .send_lazy()
        .map_err(|error| format!("Download failed: {error}"))?;

    if !(200..300).contains(&response.status_code) {
        return Err(format!(
            "Download returned HTTP {} {}",
            response.status_code, response.reason_phrase,
        ));
    }

    let mut output = File::create(destination)
        .map_err(|error| format!("Could not create {}: {error}", destination.display()))?;

    let actual = copy_hashed(&mut response, &mut output).map_err(|error| {
        format!(
            "Download failed while writing {}: {error}",
            destination.display()
        )
    })?;

    match sha256 {
        Some(expected) if !expected.eq_ignore_ascii_case(&actual) => Err(
            "The download is corrupt or was modified (checksum mismatch). Try again.".to_owned(),
        ),
        _ => Ok(()),
    }
}

/// Copies everything and returns the SHA-256 of the data in hex.
fn copy_hashed(input: &mut impl Read, output: &mut impl Write) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];

    loop {
        let count = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };

        hasher.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }

    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn extract_zip(archive_path: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination)
        .map_err(|error| format!("Could not create {}: {error}", destination.display()))?;

    let file = File::open(archive_path)
        .map_err(|error| format!("Could not open {}: {error}", archive_path.display()))?;

    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| format!("Could not read ZIP {}: {error}", archive_path.display()))?;

    archive
        .extract(destination)
        .map_err(|error| format!("Could not extract {}: {error}", archive_path.display()))
}

fn replace_installation(game_path: &Path, staged: &Path, version: &str) -> Result<(), String> {
    let destination = game_path.join("YgoMaster");

    let backup = game_path.join(BACKUPS[0]);

    // A backup without an installation means an earlier run was interrupted, so
    // the backup is the only copy left. Restore it instead of deleting it.
    if backup.exists() && !destination.exists() {
        fs::rename(&backup, &destination).map_err(|error| {
            format!("Could not restore the previous YgoMaster installation: {error}")
        })?;
    }

    let had_existing = destination.exists();

    if had_existing {
        rotate_backups(game_path)?;
    }

    if had_existing {
        fs::rename(&destination, &backup).map_err(|error| {
            format!(
                "Could not move the existing YgoMaster installation. \
Close YgoMaster/Master Duel and try again: {error}"
            )
        })?;
    }

    let previous = had_existing.then_some(backup.as_path());

    let result = install_staged(staged, &destination, version, previous);

    if let Err(error) = result {
        if destination.exists() {
            let _ = fs::remove_dir_all(&destination);
        }

        if had_existing
            && backup.exists()
            && let Err(restore_error) = fs::rename(&backup, &destination)
        {
            return Err(format!(
                "{error}\nAdditionally, restoring the previous installation failed: {restore_error}"
            ));
        }

        return Err(error);
    }

    Ok(())
}

/// Drops the oldest backup and frees the name of the newest.
fn rotate_backups(game_path: &Path) -> Result<(), String> {
    let oldest = game_path.join(BACKUPS[BACKUPS.len() - 1]);

    // With a free slot, everything can shift without deleting anything.
    let end = BACKUPS
        .iter()
        .position(|name| !game_path.join(name).exists())
        .unwrap_or(BACKUPS.len() - 1);

    if oldest.exists() && end == BACKUPS.len() - 1 {
        fs::remove_dir_all(&oldest).map_err(|error| {
            format!("Could not remove old backup {}: {error}", oldest.display())
        })?;
    }

    for index in (0..end).rev() {
        fs::rename(
            game_path.join(BACKUPS[index]),
            game_path.join(BACKUPS[index + 1]),
        )
        .map_err(|error| format!("Could not rotate backups: {error}"))?;
    }

    Ok(())
}

fn install_staged(
    staged: &Path,
    destination: &Path,
    version: &str,
    previous: Option<&Path>,
) -> Result<(), String> {
    copy_directory(staged, destination)?;

    validate_staged_installation(destination)?;

    fs::write(destination.join(VERSION_FILE), format!("{version}\n"))
        .map_err(|error| format!("Could not write launcher version marker: {error}"))?;

    carryover::record_release(destination)?;

    if let Some(previous) = previous {
        carryover::carry_over(previous, destination)?;
    }

    Ok(())
}

fn copy_directory(source: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination)
        .map_err(|error| format!("Could not create {}: {error}", destination.display()))?;

    let entries = fs::read_dir(source)
        .map_err(|error| format!("Could not read {}: {error}", source.display()))?;

    for entry in entries {
        let entry = entry.map_err(|error| format!("Could not read directory entry: {error}"))?;

        let source_path = entry.path();

        let destination_path = destination.join(entry.file_name());

        let file_type = entry
            .file_type()
            .map_err(|error| format!("Could not inspect {}: {error}", source_path.display()))?;

        if file_type.is_dir() {
            copy_directory(&source_path, &destination_path)?;
        } else if file_type.is_file() {
            fs::copy(&source_path, &destination_path)
                .map_err(|error| format!("Could not copy {}: {error}", source_path.display()))?;
        } else {
            return Err(format!(
                "Unsupported file type in YgoMaster archive: {}",
                source_path.display()
            ));
        }
    }

    Ok(())
}

fn validate_game(game_path: &Path) -> Result<(), String> {
    if !game_path.join("masterduel.exe").is_file() {
        return Err("masterduel.exe was not found.".to_owned());
    }

    if !game_path.join("masterduel_Data").is_dir() {
        return Err("masterduel_Data was not found.".to_owned());
    }

    Ok(())
}

fn validate_base_release(ygo_master: &Path) -> Result<(), String> {
    require_file(ygo_master, "YgoMasterClient.exe")?;

    require_file(ygo_master, "YgoMaster.exe")?;

    require_file(ygo_master, "Data/ClientData/ClientSettings.json")?;

    Ok(())
}

fn validate_staged_installation(ygo_master: &Path) -> Result<(), String> {
    validate_base_release(ygo_master)?;

    if cfg!(target_os = "linux") {
        require_file(ygo_master, "MonoRun.exe")?;

        if !ygo_master.join("mono").is_dir() {
            return Err("Linux YgoMaster installation is missing mono/.".to_owned());
        }
    }

    Ok(())
}

fn require_file(root: &Path, relative: &str) -> Result<(), String> {
    let path = root.join(relative);

    if path.is_file() {
        Ok(())
    } else {
        Err(format!("YgoMaster installation is missing {relative}."))
    }
}

pub struct WorkDirectory {
    pub path: PathBuf,
}

impl WorkDirectory {
    pub fn create() -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();

        let path = std::env::temp_dir().join(format!("ygolauncher-{}-{nonce}", process::id(),));

        fs::create_dir_all(&path)
            .map_err(|error| format!("Could not create temporary directory: {error}"))?;

        Ok(Self { path })
    }
}

impl Drop for WorkDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn staged_release(root: &Path) -> PathBuf {
        let staged = root.join("staged");

        for file in [
            "YgoMasterClient.exe",
            "YgoMaster.exe",
            "MonoRun.exe",
            "mono/runtime",
            "Data/ClientData/ClientSettings.json",
        ] {
            write(&staged.join(file), "new");
        }

        staged
    }

    #[test]
    fn copy_hashed_matches_a_known_digest() {
        let mut output = Vec::new();
        let digest = copy_hashed(&mut "abc".as_bytes(), &mut output).unwrap();

        assert_eq!(output, b"abc");
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn an_interrupted_install_keeps_the_only_copy() {
        let work = WorkDirectory::create().unwrap();
        let game = work.path.join("game");
        let staged = staged_release(&work.path);

        // The previous run moved the installation away and then died.
        write(&game.join(".ygolauncher-backup/deck.json"), "precious");

        replace_installation(&game, &staged, "v2").unwrap();

        assert!(game.join("YgoMaster/YgoMasterClient.exe").is_file());
        assert_eq!(
            fs::read_to_string(game.join(".ygolauncher-backup/deck.json")).unwrap(),
            "precious"
        );
    }

    #[test]
    fn the_three_newest_backups_are_kept() {
        let work = WorkDirectory::create().unwrap();
        let game = work.path.join("game");
        let staged = staged_release(&work.path);

        for number in 1..=6 {
            replace_installation(&game, &staged, &format!("v{number}")).unwrap();
        }

        let version = |name: &str| fs::read_to_string(game.join(name).join(VERSION_FILE)).unwrap();

        assert_eq!(version("YgoMaster"), "v6\n");
        assert_eq!(BACKUPS.map(version), ["v5\n", "v4\n", "v3\n"]);
    }

    #[test]
    fn a_failed_install_restores_the_previous_one() {
        let work = WorkDirectory::create().unwrap();
        let game = work.path.join("game");

        write(&game.join("YgoMaster/deck.json"), "precious");

        // An incomplete release fails validation.
        let staged = work.path.join("broken");
        write(&staged.join("YgoMaster.exe"), "new");

        assert!(replace_installation(&game, &staged, "v2").is_err());
        assert_eq!(
            fs::read_to_string(game.join("YgoMaster/deck.json")).unwrap(),
            "precious"
        );
    }

    /// Downloads the real release into a fake game folder:
    /// `cargo test -- --ignored`
    #[test]
    #[ignore = "needs network access"]
    fn installs_the_latest_release() {
        let work = WorkDirectory::create().unwrap();
        let game = work.path.join("game");

        write(&game.join("masterduel.exe"), "");
        fs::create_dir_all(game.join("masterduel_Data")).unwrap();

        // A pinned older release, then an update that keeps player changes.
        install_or_repair(&game, Some("v1.80"), |_| {}).unwrap();
        write(&game.join("YgoMaster/Data/Players/Local/deck.json"), "mine");

        let settings = game.join("YgoMaster").join(crate::client::SETTINGS_FILE);
        let mut edited = crate::client::read_settings_file(&settings).unwrap();
        assert_eq!(edited["DeckEditorShowStats"], false);
        edited["DeckEditorShowStats"] = true.into();
        crate::client::write_settings_file(&settings, &edited).unwrap();

        install_or_repair(&game, None, |_| {}).unwrap();

        let updated = crate::client::read_settings_file(&settings).unwrap();
        assert_eq!(updated["DeckEditorShowStats"], true);
        assert!(
            game.join("YgoMaster/Data/Players/Local/deck.json")
                .is_file()
        );
        assert_ne!(
            fs::read_to_string(game.join("YgoMaster").join(VERSION_FILE)).unwrap(),
            "v1.80\n"
        );
        assert!(install_or_repair(&game, Some("v0.0-none"), |_| {}).is_err());
    }
}
