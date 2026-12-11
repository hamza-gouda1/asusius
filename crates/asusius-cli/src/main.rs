// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::env;
use std::path::Path;
use std::process;

use asusius_cli::{run_with_sysfs, Cli, Command, McpArgs, VERSION};
use asusius_sys::sysfs::SysfsBackend;
use clap::Parser;

fn main() {
    let mut args: Vec<String> = env::args().collect();
    // Fast path for `--version` / `-V` (<1 ms cold start).
    if args.len() == 2 && matches!(args[1].as_str(), "--version" | "-V") {
        println!("asusius {VERSION}");
        return;
    }
    let invoked_as_mcp = args
        .first()
        .and_then(|a| Path::new(a).file_name())
        .and_then(|n| n.to_str())
        .map(|n| n == "asusius-mcp")
        .unwrap_or(false);

    let cli = if invoked_as_mcp {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            println!("usage: asusius-mcp [--print-config]");
            return;
        }
        Cli {
            json: false,
            command: Command::Mcp(McpArgs {
                print_config: args.iter().any(|a| a == "--print-config"),
            }),
        }
    } else {
        if args.len() >= 2 && args[1] == "mcp" && args.len() == 2 {
            // Fast path directly into MCP stdio server.
            let sysfs = SysfsBackend::from_env();
            let code = asusius_cli::run_with_sysfs(
                Cli {
                    json: false,
                    command: Command::Mcp(McpArgs {
                        print_config: false,
                    }),
                },
                sysfs,
            )
            .0;
            process::exit(code);
        }
        let _ = &mut args;
        Cli::parse()
    };

    let sysfs = SysfsBackend::from_env();
    let (code, output) = run_with_sysfs(cli, sysfs);
    if !output.is_empty() {
        if code == 0 {
            println!("{output}");
        } else {
            eprintln!("{output}");
        }
    }
    process::exit(code);
}
