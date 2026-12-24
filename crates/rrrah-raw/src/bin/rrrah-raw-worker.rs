//! Single-shot isolated RAW decoder worker process.
//!
//! Binary stdout is strictly reserved for the versioned worker protocol; all
//! diagnostics go to stderr.

use std::{io, process::ExitCode};

fn main() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    match rrrah_raw::serve_raw_worker_once(&mut input, &mut output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = io::Write::write_all(&mut io::stderr(), format!("rrrah-raw-worker: {err}\n").as_bytes());
            ExitCode::FAILURE
        }
    }
}
