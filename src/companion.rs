//! Local-only launcher for independently installed upstream desktop companions.
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{io, os::windows::process::CommandExt, path::PathBuf, process::Command};

const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

pub(crate) fn open() -> io::Result<()> {
    Command::new(std::env::current_exe()?)
        .arg("--companion")
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()?;
    Ok(())
}

pub(crate) fn run(check: bool) -> i32 {
    let Some(root) = std::env::var_os("SystemRoot") else {
        eprintln!("SystemRoot indisponivel.");
        return 1;
    };
    let exe = PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let prefix = if check {
        "$SelfTest = $true\n"
    } else {
        "$SelfTest = $false\n"
    };
    let script = format!("{prefix}{}", include_str!("../scripts/companion.ps1"));
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut command = Command::new(exe);
    command.args(["-NoLogo", "-NoProfile"]);
    if check {
        command.arg("-NonInteractive");
    }
    match command
        .arg("-EncodedCommand")
        .arg(STANDARD.encode(bytes))
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("Falha iniciando Companion: {e}");
            1
        }
    }
}
