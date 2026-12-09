// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use asusius_gui::lean::apply_renderer_before_gtk_init;
use asusius_gui::shell::build_application;
use asusius_gui::VERSION;
use clap::Parser;
use gtk4::glib;
use gtk4::prelude::*;

#[derive(Debug, Parser)]
#[command(name = "asusius-gui", version = VERSION, about = "Asusius GTK4 & libadwaita control centre")]
struct Args {
    /// Open directly on a named page (e.g. dashboard, performance, fans, updates).
    #[arg(short, long)]
    page: Option<String>,

    /// Opt-in QA self-audit / memory soak mode (available only with --features qa).
    #[cfg(feature = "qa")]
    #[arg(long)]
    qa_audit: bool,

    #[cfg(feature = "qa")]
    #[arg(long)]
    soak: bool,
}

fn main() -> glib::ExitCode {
    let args = Args::parse();
    let _renderer = apply_renderer_before_gtk_init();

    #[cfg(feature = "qa")]
    if args.qa_audit || args.soak {
        eprintln!(
            "asusius-gui qa stub: qa_audit={} soak={} (full Stage 4 harness pending)",
            args.qa_audit, args.soak
        );
        return glib::ExitCode::SUCCESS;
    }

    let app = build_application(args.page);
    let empty: [&str; 0] = [];
    app.run_with_args(&empty)
}
