#![cfg(target_os = "linux")]

mod desktops;
mod service;
mod update;
mod viewer;

use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let result = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [flag] if flag == "--version" => {
            println!("{VERSION}");
            Ok(())
        }
        [flag] if flag == "--resource-limits-supported" => Ok(()),
        [flag] if flag == "--manage" => desktops::manage(),
        [flag, id] if flag == "--view" => desktops::view(id, false),
        [flag, id] if flag == "--screenshot" => desktops::view(id, true),
        [flag] if flag == "--serve" => service::serve(),
        [flag] if flag == "--install" => update::install_current(),
        [flag] if flag == "--update" || flag == "update" => update::update(),
        [flag] if flag == "--status" => {
            println!(
                "{}",
                serde_json::json!({"version": VERSION, "ready": service::healthy(VERSION)})
            );
            Ok(())
        }
        [] => {
            println!("orb-desktop --version | --status | --install | --update | --serve");
            Ok(())
        }
        _ => Err("Unknown argument. Run orb-desktop without arguments for usage.".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
