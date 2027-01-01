/// Every message goes through `plain`, because most contain something from a file or a database
macro_rules! println {
    () => { std::println!() };
    ($($t:tt)*) => { std::println!("{}", $crate::render::plain(&format!($($t)*))) };
}
macro_rules! eprintln {
    () => { std::eprintln!() };
    ($($t:tt)*) => { std::eprintln!("{}", $crate::render::plain(&format!($($t)*))) };
}

mod args;
mod command;
mod docs;
mod duckdb;
mod exec;
mod help;
mod lsp;
mod postgres;
mod project;
mod render;
mod report;
mod session;
mod sql_files;

use args::Request;
use std::path::Path;
use std::process::ExitCode;

/// Exit codes
const UNPROVEN: u8 = 1;
const ERROR: u8 = 2;

/// The stack size of the thread that runs the proofs
const STACK: usize = 64 << 20;

fn main() -> ExitCode {
    match args::parse(std::env::args_os().skip(1).collect()) {
        Ok(Request::Text(text)) => {
            // The reader may close the output early, as `head` does
            let _ = std::io::Write::write_all(&mut std::io::stdout(), format!("{text}\n").as_bytes());
            ExitCode::SUCCESS
        }
        Ok(Request::Lsp) => lsp::main(),
        Ok(Request::Init(dir)) => init(&dir),
        Ok(Request::Run(input, command)) => {
            // Expressions are processed recursively, so use a stack that is large enough for deep ones
            let code = std::thread::scope(|s| {
                let thread = std::thread::Builder::new().stack_size(STACK);
                thread
                    .spawn_scoped(s, || command::run(&input, &*command))
                    .expect("spawn a thread")
                    .join()
            });
            // Also after an internal error
            ExitCode::from(match code.unwrap_or(ERROR) {
                0 => 0,
                code => command.after_failure(code),
            })
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(ERROR)
        }
    }
}

fn init(dir: &Path) -> ExitCode {
    match project::init(dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(ERROR)
        }
    }
}
