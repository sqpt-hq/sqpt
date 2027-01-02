//! What the tests of the commands share. Each file in `tests` is a program of its own, and does not use all of it
#![allow(dead_code)]

pub mod casts;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// An empty directory for one test. Two tests cannot use the same name
pub fn empty_dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// The exit code, and everything that was printed
pub fn result(o: Output) -> (i32, String) {
    let text = String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap();
    (o.status.code().unwrap(), text)
}

pub fn sqpt(dir: &Path, args: &[&str]) -> (i32, String) {
    result(
        Command::new(env!("CARGO_BIN_EXE_sqpt"))
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap(),
    )
}

/// Also creates the directories above the file
pub fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
