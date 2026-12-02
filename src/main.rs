mod cli;
mod collect;
mod config;
mod model;
mod sampler;
mod tui;

use clap::Parser;
use cli::{CliArgs, run_bench_cli, run_dump_sensors_cli, run_once_cli};
use config::AppConfig;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args = CliArgs::parse();
    if let Err(e) = args.validate() {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }

    let mut cfg = AppConfig::load();
    if let Some(ms) = args.interval_ms {
        cfg.interval_ms = ms.clamp(250, 10_000);
    }

    if args.dump_sensors {
        return match run_dump_sensors_cli(args.json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if let Some(seconds) = args.bench_seconds {
        return match run_bench_cli(seconds, &cfg, args.json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if args.once {
        return match run_once_cli(args.window_ms.unwrap_or(500), args.with_processes, args.json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }

    match tui::run_tui(cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tui error: {e}");
            ExitCode::FAILURE
        }
    }
}
