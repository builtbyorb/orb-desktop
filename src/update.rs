use crate::{Result, VERSION, service};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

const REPO: &str = "builtbyorb/orb-desktop";
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const UNIT_NAME: &str = "orb-desktop.service";
const UNIT: &str = "[Unit]\nDescription=Orb Desktop management service\n\n[Service]\nExecStart=%h/.local/bin/orb-desktop --serve\nRestart=on-failure\nUMask=0077\n\n[Install]\nWantedBy=default.target\n";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    digest: Option<String>,
    size: u64,
    state: String,
}

struct Install {
    binary: PathBuf,
    unit: PathBuf,
}

impl Install {
    fn new() -> Result<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is unavailable")?);
        if !home.is_absolute() {
            return Err("HOME must be an absolute path".into());
        }
        let config =
            std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
        Ok(Self {
            binary: home.join(".local/bin/orb-desktop"),
            unit: config.join("systemd/user").join(UNIT_NAME),
        })
    }

    fn lock(&self) -> Result<File> {
        let dir = self.binary.parent().ok_or("Invalid installation path")?;
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(".orb-desktop.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn activate(&self, mut candidate: tempfile::NamedTempFile, version: &str) -> Result<()> {
        candidate
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        candidate.as_file().sync_all()?;
        systemctl(&["show-environment"])
            .map_err(|_| "The SSH account needs a running systemd user manager")?;
        let previous = match fs::symlink_metadata(&self.binary) {
            Ok(info) if info.file_type().is_file() => {
                let mut backup = tempfile::NamedTempFile::new_in(self.binary.parent().unwrap())?;
                io::copy(&mut File::open(&self.binary)?, &mut backup)?;
                backup.as_file().set_permissions(info.permissions())?;
                backup.as_file().sync_all()?;
                Some(backup)
            }
            Ok(_) => return Err("Orb Desktop binary path is in use".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let new_unit =
            match fs::read_to_string(&self.unit) {
                Ok(existing) if existing == UNIT => false,
                Ok(_) => return Err(
                    "The systemd unit is customized. Restore the Orb-managed unit before updating."
                        .into(),
                ),
                Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                Err(error) => return Err(error.into()),
            };
        if new_unit {
            let dir = self.unit.parent().unwrap();
            fs::create_dir_all(dir)?;
            let mut unit = tempfile::NamedTempFile::new_in(dir)?;
            unit.write_all(UNIT.as_bytes())?;
            unit.as_file().sync_all()?;
            unit.persist_noclobber(&self.unit)?;
        }
        let activated = (|| -> Result<()> {
            candidate.flush()?;
            candidate.persist(&self.binary)?;
            start_service(version)
        })();
        if let Err(error) = activated {
            let rollback = (|| -> Result<()> {
                if let Some(previous) = previous {
                    previous.persist(&self.binary)?;
                } else {
                    match fs::remove_file(&self.binary) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                if new_unit {
                    let _ = systemctl(&["disable", "--now", UNIT_NAME]);
                    fs::remove_file(&self.unit)?;
                    systemctl(&["daemon-reload"])?;
                } else {
                    systemctl(&["restart", UNIT_NAME])?;
                }
                Ok(())
            })();
            return Err(match rollback {
                Ok(()) => format!("{error}. Rolled back Orb Desktop."),
                Err(rollback) => format!("{error}. Rollback failed: {rollback}"),
            }
            .into());
        }
        println!("Orb Desktop {version} is ready.");
        Ok(())
    }
}

fn start_service(version: &str) -> Result<()> {
    systemctl(&["daemon-reload"])?;
    systemctl(&["restart", UNIT_NAME])?;
    for _ in 0..30 {
        if service::healthy(version) {
            return systemctl(&["enable", UNIT_NAME]);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err("The management service failed its health check".into())
}

fn systemctl(args: &[&str]) -> Result<()> {
    let result = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "systemctl --user {} failed: {}",
            args[0],
            String::from_utf8_lossy(&result.stderr).trim()
        )
        .into());
    }
    Ok(())
}

pub fn install_current() -> Result<()> {
    let install = Install::new()?;
    let _lock = install.lock()?;
    if install.binary.is_file() {
        let installed = version_at(&install.binary)?;
        let candidate = Version::parse(VERSION)?;
        if installed > candidate {
            return Err("A newer Orb Desktop version is already installed".into());
        }
        if installed == candidate && service::healthy(VERSION) {
            println!("Orb Desktop {VERSION} is ready.");
            return Ok(());
        }
    }
    let mut staged = tempfile::NamedTempFile::new_in(install.binary.parent().unwrap())?;
    io::copy(&mut File::open(std::env::current_exe()?)?, &mut staged)?;
    install.activate(staged, VERSION)
}

pub fn update() -> Result<()> {
    let install = Install::new()?;
    let _lock = install.lock()?;
    let token = release_token()?;
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(60))
        .redirects(0)
        .build();
    let release: Release = request(
        &agent,
        &format!("https://api.github.com/repos/{REPO}/releases/latest"),
        "application/vnd.github+json",
        token.as_deref(),
    )?
    .into_json()?;
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .ok_or("Invalid release tag")?,
    )?;
    // Read the installed binary under the lock so a second updater cannot downgrade a newer build.
    let running = version_at(&install.binary)?;
    if version <= running {
        let running = running.to_string();
        if !service::healthy(&running) {
            if fs::read_to_string(&install.unit)? != UNIT {
                return Err("The systemd unit is customized. Restore the Orb-managed unit before restarting.".into());
            }
            start_service(&running)?;
        }
        println!("Orb Desktop {running} is up to date.");
        return Ok(());
    }
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        _ => return Err("This Linux architecture has no Orb Desktop build".into()),
    };
    let name = format!("orb-desktop-linux-{arch}");
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == name && asset.state == "uploaded")
        .ok_or("The release has no compatible Orb Desktop binary")?;
    let url = format!(
        "https://api.github.com/repos/{REPO}/releases/assets/{}",
        asset.id
    );
    let response = request(&agent, &url, "application/octet-stream", token.as_deref())?;
    let response = match response.status() {
        301 | 302 | 303 | 307 | 308 => {
            let location = response
                .header("Location")
                .ok_or("Missing GitHub download URL")?;
            if !location.starts_with("https://release-assets.githubusercontent.com/")
                && !location.starts_with("https://objects.githubusercontent.com/")
            {
                return Err("Unexpected GitHub asset download host".into());
            }
            request(&agent, location, "application/octet-stream", None)?
        }
        _ => response,
    };
    if response.status() != 200 {
        return Err("GitHub did not provide a binary download".into());
    }
    let mut staged = tempfile::NamedTempFile::new_in(install.binary.parent().unwrap())?;
    verify_download(response.into_reader(), staged.as_file_mut(), &asset)?;
    install.activate(staged, &version.to_string())
}

fn version_at(path: &Path) -> Result<Version> {
    let output = Command::new(path).arg("--version").output()?;
    if !output.status.success() {
        return Err("Couldn’t determine the installed Orb Desktop version".into());
    }
    Ok(Version::parse(std::str::from_utf8(&output.stdout)?.trim())?)
}

fn verify_download(
    mut source: impl Read,
    mut destination: impl Write,
    asset: &Asset,
) -> Result<()> {
    let expected = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("The release asset has no valid SHA-256 digest")?;
    if !(1..=MAX_BYTES).contains(&asset.size) {
        return Err("Invalid release asset size".into());
    }
    let mut hasher = Sha256::new();
    let mut remaining = asset.size;
    let mut buffer = [0_u8; 64 * 1024];
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let count = source.read(&mut buffer[..limit])?;
        if count == 0 {
            return Err("Incomplete Orb Desktop download".into());
        }
        hasher.update(&buffer[..count]);
        destination.write_all(&buffer[..count])?;
        remaining -= count as u64;
    }
    if source.read(&mut buffer[..1])? != 0
        || !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(expected)
    {
        return Err("Orb Desktop download failed verification".into());
    }
    Ok(())
}

fn request(
    agent: &ureq::Agent,
    url: &str,
    accept: &str,
    token: Option<&str>,
) -> Result<ureq::Response> {
    let mut request = agent
        .get(url)
        .set("User-Agent", "orb-desktop")
        .set("Accept", accept);
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    request.call().map_err(|error| match error {
        ureq::Error::Status(401 | 403 | 404, _) =>
            "GitHub release access failed. For a private repo, configure a read-only Orb Desktop release token on this host.".into(),
        ureq::Error::Status(code, _) => format!("GitHub release request failed (HTTP {code}).").into(),
        ureq::Error::Transport(_) => "Could not reach GitHub Releases.".into(),
    })
}

fn release_token() -> Result<Option<String>> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is unavailable")?);
    let config =
        std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    let path = config.join("orb-desktop/github-token");
    match OpenOptions::new().read(true).open(path) {
        Ok(file) => {
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
                return Err("Orb Desktop release token must be a private file (chmod 600).".into());
            }
            let mut token = String::new();
            file.take(4096).read_to_string(&mut token)?;
            let token = token.trim();
            if token.is_empty()
                || !token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err("Orb Desktop release token has an invalid format.".into());
            }
            Ok(Some(token.to_owned()))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_requires_exact_size_and_digest() {
        let bytes = b"expected asset";
        let asset = Asset {
            id: 1,
            name: "orb-desktop-linux-x86_64".into(),
            digest: Some(format!("sha256:{:x}", Sha256::digest(bytes))),
            size: bytes.len() as u64,
            state: "uploaded".into(),
        };
        let mut output = Vec::new();
        assert!(verify_download(bytes.as_slice(), &mut output, &asset).is_ok());
        assert_eq!(output, bytes);
        for invalid in [
            b"unexpected bin".as_slice(),
            b"short",
            b"expected asset extra",
        ] {
            assert!(verify_download(invalid, io::sink(), &asset).is_err());
        }
    }
}
