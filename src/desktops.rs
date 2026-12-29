use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, BufRead, Read},
    os::unix::process::CommandExt,
    time::Duration,
};
use tokio::process::Command;

const LABEL: &str = "io.pip.desktop=selkies1";
const IMAGE: &str = "lscr.io/linuxserver/webtop:ubuntu-xfce";
const PREFIX: &str = "pip-desk-";

#[derive(Serialize)]
pub struct Desktop {
    pub id: String,
    name: String,
    state: String,
}

fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn name_for_container(name: &str) -> Result<String> {
    let name = name.trim();
    if !(1..=48).contains(&name.len())
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._ -".contains(&b))
    {
        return Err("Use 1–48 letters, numbers, spaces, dots, dashes, or underscores.".into());
    }
    Ok(format!("{PREFIX}{}", hex(name.as_bytes())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn podman(args: &[&str], timeout: Duration, password: Option<&str>) -> Result<String> {
    let mut command = Command::new("podman");
    command.args(args).kill_on_drop(true);
    if let Some(password) = password {
        command.env("PASSWORD", password);
    }
    let output = tokio::time::timeout(timeout, command.output()).await??;
    if !output.status.success() {
        // Do not return container environment values to the client.
        return Err(format!(
            "Podman {} failed. Check the host’s Podman logs and permissions.",
            args[0]
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

pub async fn inventory() -> Result<Vec<Desktop>> {
    let output = podman(
        &[
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            &format!("label={LABEL}"),
            "--format",
            "{{.ID}} {{.Names}} {{.State}}",
        ],
        Duration::from_secs(10),
        None,
    )
    .await?;
    let mut items = Vec::new();
    for row in output.lines() {
        let fields: Vec<_> = row.split_whitespace().collect();
        let [id, raw, state] = fields.as_slice() else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        let Some(raw) = raw.strip_prefix(PREFIX) else {
            continue;
        };
        if !raw.is_ascii() || raw.len() > 96 || raw.len() % 2 != 0 {
            continue;
        }
        let bytes = (0..raw.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&raw[i..i + 2], 16))
            .collect::<std::result::Result<Vec<_>, _>>();
        let Ok(name) = bytes.map(String::from_utf8) else {
            continue;
        };
        let Ok(name) = name else {
            continue;
        };
        items.push(Desktop {
            id: (*id).into(),
            name,
            state: (*state).into(),
        });
    }
    items.sort_by_key(|item| item.name.to_ascii_lowercase());
    Ok(items)
}

async fn create(name: &str) -> Result<()> {
    let container = name_for_container(name)?;
    eprintln!("Checking the desktop image…");
    let found = podman(&["images", "--quiet", IMAGE], Duration::from_secs(10), None).await?;
    if found.trim().is_empty() {
        eprintln!("Downloading the Ubuntu XFCE image…");
        podman(&["pull", IMAGE], Duration::from_secs(480), None).await?;
    }
    let mut secret = [0u8; 24];
    File::open("/dev/urandom")?.read_exact(&mut secret)?;
    eprintln!("Starting the desktop container…");
    podman(
        &[
            "run",
            "-d",
            "--pull=never",
            "--name",
            &container,
            "--label",
            LABEL,
            "--shm-size=512m",
            "--pids-limit=1024",
            "-p",
            "127.0.0.1::3000",
            "-v",
            "/config",
            "-e",
            "CUSTOM_USER=pip",
            "-e",
            "PASSWORD",
            "-e",
            "SELKIES_ENCODER=vp8enc",
            "-e",
            "SELKIES_FRAMERATE=30,8-30",
            "-e",
            "SELKIES_MANUAL_WIDTH=1920",
            "-e",
            "SELKIES_MANUAL_HEIGHT=1080",
            IMAGE,
        ],
        Duration::from_secs(75),
        Some(&hex(&secret)),
    )
    .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    List,
    Create { name: String },
    Start { id: String },
}

#[tokio::main]
pub async fn manage() -> Result<()> {
    let mut input = String::new();
    io::stdin().lock().take(4096).read_line(&mut input)?;
    match serde_json::from_str(&input)? {
        Request::List => {}
        Request::Create { name } => create(&name).await?,
        Request::Start { id } => {
            let target = inventory()
                .await?
                .into_iter()
                .find(|item| item.id == id)
                .ok_or("Desktop unavailable. Refresh the list.")?;
            if target.state != "running" {
                eprintln!("Starting the desktop…");
                podman(&["start", &id], Duration::from_secs(45), None).await?;
            }
        }
    }
    println!("{}", serde_json::to_string(&inventory().await?)?);
    Ok(())
}

pub fn view(id: &str) -> Result<()> {
    if !valid_id(id) {
        return Err("Invalid desktop identifier".into());
    }
    let result = std::process::Command::new("podman")
        .args([
            "inspect",
            "--format",
            "{{index .Config.Labels \"io.pip.desktop\"}} {{.State.Running}}",
            id,
        ])
        .output()?;
    if !result.status.success() || result.stdout.trim_ascii() != b"selkies1 true" {
        return Err("The selected desktop is unavailable or stopped".into());
    }
    // Replace the viewer command only. Closing this SSH channel leaves the desktop container running.
    Err(std::process::Command::new("podman")
        .args([
            "exec",
            "-i",
            "--user",
            "abc",
            id,
            "/usr/bin/python3",
            "-u",
            "-c",
            include_str!("viewer.py"),
        ])
        .exec()
        .into())
}
