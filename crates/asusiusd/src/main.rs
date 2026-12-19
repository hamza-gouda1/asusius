// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::process;

use asusius_sys::sysfs::SysfsBackend;
use asusiusd::{default_paths, run_daemon, VERSION};
use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "asusiusd",
    version = VERSION,
    about = "Asusius user automation, Game Mode, RGB effects, analytics, and Unix IPC daemon"
)]
struct DaemonCli {
    #[arg(long)]
    verbose: bool,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && matches!(args[1].as_str(), "--version" | "-V") {
        println!("asusiusd {VERSION}");
        return;
    }
    let _cli = DaemonCli::parse();
    asusius_sys::mem::configure_low_mem_allocator();
    let (cfg_path, rt_dir, st_dir) = default_paths();
    let sysfs = SysfsBackend::from_env();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("asusiusd: tokio runtime failed: {e}");
            process::exit(1);
        }
    };
    if let Err(e) = rt.block_on(run_daemon(sysfs, &cfg_path, &rt_dir, &st_dir, None)) {
        eprintln!("asusiusd: {e}");
        process::exit(1);
    }
}
