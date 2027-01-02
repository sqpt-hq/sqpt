//! Opens a file in the web browser of the user

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// The command of the operating system that opens a file with the program that the user chose
const OPENER: &[&str] = if cfg!(target_os = "macos") {
    &["open"]
} else if cfg!(windows) {
    // Unlike `start`, it does not go through a shell, which would interpret characters in the path
    &["rundll32", "url.dll,FileProtocolHandler"]
} else {
    &["xdg-open"]
};

/// How long to wait for an error. Some openers keep running as long as the browser does
const WAIT: Duration = Duration::from_secs(3);

pub fn open(file: &Path) -> Result<(), String> {
    let name = OPENER[0];
    // An absolute path cannot be mistaken for an option
    let path = std::path::absolute(file).map_err(|e| e.to_string())?;
    let mut child = Command::new(name)
        .args(&OPENER[1..])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => format!("there is no `{name}` command"),
            _ => format!("`{name}`: {e}"),
        })?;
    let start = Instant::now();
    while start.elapsed() < WAIT {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(format!("`{name}` failed ({s})")),
            Ok(None) => sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("`{name}`: {e}")),
        }
    }
    Ok(())
}
