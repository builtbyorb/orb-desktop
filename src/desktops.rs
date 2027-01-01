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

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
struct Limits {
    cpu: f64,
    ram: u64,
    pids: u32,
    fps: u32,
    threaded: bool,
}

impl Limits {
    fn validate(self, previous: Option<Self>) -> Result<()> {
        if previous.is_none_or(|old| old.cpu != self.cpu)
            && (!(0.25..=1024.0).contains(&self.cpu) || (self.cpu * 4.0).fract() != 0.0)
        {
            return Err("Choose a CPU limit from 0.25 to 1024 cores in quarter-core steps.".into());
        }
        if previous.is_none_or(|old| old.ram != self.ram) && !(512..=1_048_576).contains(&self.ram)
        {
            return Err("Choose a RAM limit from 512 to 1,048,576 MiB.".into());
        }
        if previous.is_none_or(|old| old.pids != self.pids) && !(256..=65_536).contains(&self.pids)
        {
            return Err("Choose a task limit from 256 to 65,536.".into());
        }
        if previous.is_none_or(|old| old.fps != self.fps) && !(8..=120).contains(&self.fps) {
            return Err("Choose a frame rate from 8 to 120 FPS.".into());
        }
        Ok(())
    }

    fn flags(self, previous: Option<Self>) -> Vec<String> {
        let mut args = Vec::new();
        if previous.is_none_or(|old| old.cpu != self.cpu) {
            args.push(format!("--cpus={}", self.cpu));
        }
        if previous.is_none_or(|old| old.ram != self.ram) {
            args.push(format!("--memory={}m", self.ram));
            args.push(format!("--memory-swap={}m", self.ram * 2));
        }
        if previous.is_none_or(|old| old.pids != self.pids) {
            args.push(format!("--pids-limit={}", self.pids));
        }
        if previous.is_none_or(|old| old.fps != self.fps) {
            args.extend([
                "--env".into(),
                format!("SELKIES_FRAMERATE={},8-{}", self.fps, self.fps),
            ]);
        }
        if previous.is_none_or(|old| old.threaded != self.threaded) {
            args.extend([
                "--env".into(),
                format!("SELKIES_CPU_ENCODE_THREADING={}", self.threaded),
            ]);
        }
        args
    }
}

async fn managed_desktop(id: &str) -> Result<Desktop> {
    if !valid_id(id) {
        return Err("Invalid desktop identifier.".into());
    }
    inventory()
        .await?
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| "Desktop unavailable. Refresh the list.".into())
}

async fn limits(id: &str) -> Result<Limits> {
    let raw = podman(&[
        "inspect", "--format",
        "{{.HostConfig.CpuQuota}} {{.HostConfig.CpuPeriod}} {{.HostConfig.Memory}} {{.HostConfig.PidsLimit}}
{{range .Config.Env}}{{println .}}{{end}}",
        id,
    ], Duration::from_secs(10), None).await?;
    parse_limits(&raw)
}

fn parse_limits(raw: &str) -> Result<Limits> {
    let mut lines = raw.lines();
    let fields = lines
        .next()
        .ok_or("Missing resource information.")?
        .split_whitespace()
        .map(str::parse::<i64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let [quota, period, bytes, pids] = fields.as_slice() else {
        return Err("Invalid resource information.".into());
    };
    let mut fps = 30;
    let mut threaded = false;
    for line in lines {
        if let Some(value) = line.strip_prefix("SELKIES_FRAMERATE=") {
            fps = value
                .split([',', '-'])
                .next()
                .and_then(|part| part.parse().ok())
                .unwrap_or(30);
        } else if let Some(value) = line.strip_prefix("SELKIES_CPU_ENCODE_THREADING=") {
            threaded = value.eq_ignore_ascii_case("true");
        }
    }
    Ok(Limits {
        cpu: (*quota).max(0) as f64
            / if *period > 0 {
                *period as f64
            } else {
                100_000.0
            },
        ram: (*bytes).max(0) as u64 / 1_048_576,
        pids: u32::try_from((*pids).max(0))?,
        fps,
        threaded,
    })
}

async fn maximum() -> Option<Limits> {
    let raw = podman(
        &["info", "--format", "{{.Host.CPUs}} {{.Host.MemTotal}}"],
        Duration::from_secs(10),
        None,
    )
    .await
    .ok()?;
    let mut fields = raw.split_whitespace();
    let maximum = Limits {
        cpu: fields.next()?.parse::<u32>().ok()?.min(1024) as f64,
        ram: (fields.next()?.parse::<u64>().ok()? / 1_048_576).min(1_048_576),
        pids: 65_536,
        fps: 120,
        threaded: true,
    };
    maximum.validate(None).ok().map(|()| maximum)
}

fn check_live_usage(previous: Limits, next: Limits, bytes: u64, pids: u64) -> Result<()> {
    if previous.ram != next.ram && next.ram.saturating_mul(1_048_576) <= bytes {
        return Err(
            "RAM cap is at or below current usage. Close apps or stop the desktop first.".into(),
        );
    }
    if previous.pids != next.pids && u64::from(next.pids) <= pids {
        return Err(
            "Task cap is at or below current usage. Close apps or stop the desktop first.".into(),
        );
    }
    Ok(())
}

async fn configure(id: &str, previous: Limits, next: Limits) -> Result<bool> {
    let target = managed_desktop(id).await?;
    let current = limits(id).await?;
    if previous != current {
        return Err("The resource limits changed. Reopen the editor to review them.".into());
    }
    next.validate(Some(current))?;
    let running = target.state == "running";
    if running && (current.ram != next.ram || current.pids != next.pids) {
        let usage = podman(
            &[
                "exec",
                id,
                "cat",
                "/sys/fs/cgroup/memory.current",
                "/sys/fs/cgroup/pids.current",
            ],
            Duration::from_secs(10),
            None,
        )
        .await?;
        let mut values = usage.split_whitespace();
        let bytes = values
            .next()
            .ok_or("Couldn’t read live memory usage.")?
            .parse()?;
        let pids = values
            .next()
            .ok_or("Couldn’t read live task usage.")?
            .parse()?;
        check_live_usage(current, next, bytes, pids)?;
    }
    let flags = next.flags(Some(current));
    if !flags.is_empty() {
        let mut args = vec!["update"];
        args.extend(flags.iter().map(String::as_str));
        args.push(id);
        podman(&args, Duration::from_secs(20), None).await?;
        if limits(id).await? != next {
            return Err(
                "The saved limits differ from the request. Reopen the editor to check them.".into(),
            );
        }
    }
    Ok(running && (current.fps != next.fps || current.threaded != next.threaded))
}

async fn create(name: &str, resources: Option<Limits>) -> Result<()> {
    if let Some(resources) = resources {
        resources.validate(None)?;
    }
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
    let mut args = vec![
        "run",
        "-d",
        "--pull=never",
        "--name",
        &container,
        "--label",
        LABEL,
        "--shm-size=512m",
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
        "SELKIES_MANUAL_WIDTH=1920",
        "-e",
        "SELKIES_MANUAL_HEIGHT=1080",
    ];
    let resource_args = resources.map_or_else(
        || {
            vec![
                "--pids-limit=1024".into(),
                "--env".into(),
                "SELKIES_FRAMERATE=30,8-30".into(),
            ]
        },
        |limits| limits.flags(None),
    );
    args.extend(resource_args.iter().map(String::as_str));
    args.push(IMAGE);
    let container_id = podman(&args, Duration::from_secs(75), Some(&hex(&secret))).await?;
    if let Some(expected) = resources {
        let id = container_id.trim();
        if !valid_id(id) || limits(id).await.ok() != Some(expected) {
            return Err("The desktop was created, but Orb couldn’t verify its resource limits. Refresh the desktop list.".into());
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    List,
    Create {
        name: String,
        limits: Option<Limits>,
    },
    Resources {
        id: Option<String>,
    },
    Configure {
        id: String,
        original: Limits,
        limits: Limits,
    },
    Restart {
        id: String,
    },
    Start {
        id: String,
    },
}

#[tokio::main]
pub async fn manage() -> Result<()> {
    let mut input = String::new();
    io::stdin().lock().take(4096).read_line(&mut input)?;
    match serde_json::from_str(&input)? {
        Request::List => {}
        Request::Create { name, limits } => create(&name, limits).await?,
        Request::Resources { id } => {
            let current = if let Some(id) = id {
                managed_desktop(&id).await?;
                Some(limits(&id).await?)
            } else {
                None
            };
            println!(
                "{}",
                serde_json::json!({"limits":current,"maximum":maximum().await})
            );
            return Ok(());
        }
        Request::Configure {
            id,
            original,
            limits,
        } => {
            let restart_required = configure(&id, original, limits).await?;
            println!(
                "{}",
                serde_json::json!({"restart_required":restart_required})
            );
            return Ok(());
        }
        Request::Restart { id } => {
            let target = managed_desktop(&id).await?;
            if target.state != "running" {
                return Err("This desktop is stopped. Start it from the desktop list.".into());
            }
            eprintln!("Restarting the desktop…");
            podman(&["restart", &id], Duration::from_secs(45), None).await?;
        }
        Request::Start { id } => {
            let target = managed_desktop(&id).await?;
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
