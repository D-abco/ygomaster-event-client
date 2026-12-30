use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process,
    time::{SystemTime, UNIX_EPOCH},
};

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/pixeltris/YgoMaster/releases/latest";

const LINUX_RUNTIME_URL: &str =
    "https://github.com/pixeltris/YgoMaster/releases/download/v1.50/YgoMaster-Linux-Data-v1.zip";

pub fn install_or_repair<F>(game_path: &Path, mut progress: F) -> Result<(), String>
where
    F: FnMut(&str),
{
    validate_game(game_path)?;

    let work = WorkDirectory::create()?;

    let release_archive = work.path.join("ygomaster.zip");

    let release_extract = work.path.join("release");

    progress("Checking latest YgoMaster release...");

    let (version, release_url) = latest_release()?;

    progress(&format!("Downloading YgoMaster {version}..."));

    download_release_asset(&release_url, &release_archive)?;

    progress("Extracting YgoMaster...");

    extract_zip(&release_archive, &release_extract)?;

    let staged = release_extract.join("YgoMaster");

    validate_base_release(&staged)?;

    if cfg!(target_os = "linux") {
        let runtime_archive = work.path.join("linux-runtime.zip");

        let runtime_extract = work.path.join("linux-runtime");

        progress("Downloading Linux runtime...");

        download(LINUX_RUNTIME_URL, &runtime_archive)?;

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

    replace_installation(game_path, &staged, &version)?;

    progress("Validating installation...");

    validate_staged_installation(&game_path.join("YgoMaster"))?;

    progress("Installation complete.");

    Ok(())
}
fn latest_release() -> Result<(String, String), String> {
    let response = minreq::get(LATEST_RELEASE_API)
        .with_header("User-Agent", "YgoLauncher/0.4")
        .with_header("Accept", "application/vnd.github+json")
        .with_timeout(30)
        .send()
        .map_err(|error| format!("Could not check latest YgoMaster release: {error}"))?;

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

    let download_url = assets
        .iter()
        .find(|asset| {
            asset.get("name").and_then(|value| value.as_str()) == Some(expected_asset.as_str())
        })
        .and_then(|asset| asset.get("url"))
        .and_then(|value| value.as_str())
        .ok_or_else(|| {
            format!("Latest YgoMaster release {version} does not contain {expected_asset}.")
        })?
        .to_owned();

    Ok((version, download_url))
}

fn download_release_asset(url: &str, destination: &Path) -> Result<(), String> {
    let mut response = minreq::get(url)
        .with_header("User-Agent", "YgoLauncher/0.4")
        .with_header("Accept", "application/octet-stream")
        .with_header("X-GitHub-Api-Version", "2026-03-10")
        .with_timeout(120)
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

    io::copy(&mut response, &mut output).map_err(|error| {
        format!(
            "Download failed while writing {}: {error}",
            destination.display()
        )
    })?;

    Ok(())
}

fn download(url: &str, destination: &Path) -> Result<(), String> {
    let mut response = minreq::get(url)
        .with_header("User-Agent", "YgoLauncher/0.4")
        .with_timeout(120)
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

    io::copy(&mut response, &mut output).map_err(|error| {
        format!(
            "Download failed while writing {}: {error}",
            destination.display()
        )
    })?;

    Ok(())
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

    let backup = game_path.join(".ygolauncher-backup");

    if backup.exists() {
        fs::remove_dir_all(&backup).map_err(|error| {
            format!("Could not remove old backup {}: {error}", backup.display())
        })?;
    }

    let had_existing = destination.exists();

    if had_existing {
        fs::rename(&destination, &backup).map_err(|error| {
            format!(
                "Could not move the existing YgoMaster installation. \
Close YgoMaster/Master Duel and try again: {error}"
            )
        })?;
    }

    let result = install_staged(staged, &destination, version);

    if let Err(error) = result {
        if destination.exists() {
            let _ = fs::remove_dir_all(&destination);
        }

        if had_existing && backup.exists() {
            if let Err(restore_error) = fs::rename(&backup, &destination) {
                return Err(format!(
                    "{error}\n\
Additionally, restoring the previous installation failed: \
{restore_error}"
                ));
            }
        }

        return Err(error);
    }

    Ok(())
}

fn install_staged(staged: &Path, destination: &Path, version: &str) -> Result<(), String> {
    copy_directory(staged, destination)?;

    validate_staged_installation(destination)?;

    fs::write(
        destination.join(".ygolauncher-version"),
        format!("{version}\n"),
    )
    .map_err(|error| format!("Could not write launcher version marker: {error}"))?;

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

struct WorkDirectory {
    path: PathBuf,
}

impl WorkDirectory {
    fn create() -> Result<Self, String> {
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
