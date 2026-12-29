use crate::{Result, VERSION};
use axum::{Json, Router, http::StatusCode, routing::get};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixStream,
    },
    path::PathBuf,
    time::Duration,
};
use tokio::{net::UnixListener, process::Command};

pub fn socket_path() -> Result<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unavailable")?;
    Ok(PathBuf::from(runtime).join("orb-desktop.sock"))
}

#[tokio::main]
pub async fn serve() -> Result<()> {
    let socket = socket_path()?;
    match fs::symlink_metadata(&socket) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            if UnixStream::connect(&socket).is_ok() {
                return Err("Orb Desktop is already running".into());
            }
            fs::remove_file(&socket)?;
        }
        Ok(_) => return Err("Orb Desktop socket path is in use".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let app = Router::new()
        .route(
            "/health",
            get(|| async { Json(json!({"version": VERSION})) }),
        )
        .route("/desktops", get(desktops));
    axum::serve(listener, app).await?;
    Ok(())
}

async fn desktops() -> std::result::Result<Json<Value>, (StatusCode, &'static str)> {
    let mut command = Command::new("podman");
    command
        .args([
            "ps",
            "--all",
            "--filter",
            "label=io.pip.desktop=selkies1",
            "--format=json",
        ])
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(8), command.output())
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .filter(|output| output.status.success())
        .ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "Podman desktop inventory is unavailable",
        ))?;
    let desktops = serde_json::from_slice(&output.stdout).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "Podman returned invalid desktop inventory",
        )
    })?;
    Ok(Json(desktops))
}

pub fn healthy(version: &str) -> bool {
    fn check(version: &str) -> Result<bool> {
        let mut socket = UnixStream::connect(socket_path()?)?;
        socket.set_read_timeout(Some(Duration::from_millis(500)))?;
        socket.set_write_timeout(Some(Duration::from_millis(500)))?;
        socket
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut response = String::new();
        socket.take(4096).read_to_string(&mut response)?;
        let Some((head, body)) = response.split_once("\r\n\r\n") else {
            return Ok(false);
        };
        Ok(head.starts_with("HTTP/1.1 200 ")
            && serde_json::from_str::<Value>(body)?["version"].as_str() == Some(version))
    }
    check(version).unwrap_or(false)
}
