//! A stand-in for llama.cpp's `llama-fit-params`: it prints the flags
//! `--fit` would choose for the model `-m` names, as one line on stdout.
//! - the context is `-c`'s when given, else 16384;
//! - `fit-params.json` in `FAKE_LOG_DIR`, while it's there, says more:
//!   `{"overrides": "<-ot patterns>"}` puts a mixture of experts' experts
//!   on the CPU, and `{"fails": true}` says the model doesn't fit, as
//!   llama.cpp does.

use std::env;
use std::path::Path;
use std::process::ExitCode;

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|arg| arg == name).and_then(|at| args.get(at + 1)).cloned()
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let told: serde_json::Value = env::var_os("FAKE_LOG_DIR")
        .and_then(|dir| std::fs::read(Path::new(&dir).join("fit-params.json")).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let Some(model) = flag(&args, "-m").filter(|model| Path::new(model).is_file()) else {
        eprintln!("llama_model_load: error loading model: failed to open the model");
        return ExitCode::FAILURE;
    };
    if told["fails"] == true {
        eprintln!("common_fit_params: was unable to fit model into device memory by reducing context, abort");
        eprintln!("main: failed to fit CLI arguments to free memory, exiting...");
        return ExitCode::FAILURE;
    }
    let context = flag(&args, "-c").unwrap_or_else(|| "16384".to_owned());
    eprintln!("main: fitting {model}; printing fitted CLI arguments to stdout...");
    let mut line = format!("-c {context} -ngl 99");
    if let Some(overrides) = told["overrides"].as_str() {
        line.push_str(&format!(" -ot \"{overrides}\""));
    }
    println!("{line}");
    ExitCode::SUCCESS
}
