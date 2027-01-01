// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

#[cfg(feature = "qa")]
use std::path::PathBuf;

use asusius_gui::lean::apply_renderer_before_gtk_init;
use asusius_gui::review::ReviewLaunchConfig;
use asusius_gui::shell::build_application_with_review;
use asusius_gui::VERSION;
use clap::Parser;
use gtk4::glib;
use gtk4::prelude::*;

#[derive(Debug, Parser)]
#[command(
    name = "asusius-gui",
    version = VERSION,
    about = "Asusius GTK4 & libadwaita control centre"
)]
struct Args {
    /// Open directly on a named page (e.g. dashboard, performance, fans, updates).
    #[arg(short, long)]
    page: Option<String>,

    /// Enable live click-to-highlight UI review & comment mode (also ASUSIUS_REVIEW=1).
    #[arg(long)]
    review: bool,

    /// Output Markdown file for `--review` notes (defaults to build/review-notes.md in repo).
    #[arg(long)]
    review_file: Option<std::path::PathBuf>,

    /// Opt-in QA responsive audit across all 21 pages (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long)]
    qa_audit: bool,

    /// Opt-in single-sweep memory & /proc/self/maps measurement (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long)]
    measure: bool,

    /// Opt-in multi-sweep memory leak soak verification (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long)]
    soak: bool,

    /// Number of full 21-page sweeps for `--soak` (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long, default_value_t = 3)]
    soak_sweeps: usize,

    /// Optional wall-clock duration in seconds for `--soak` (e.g. 600 for 10m).
    #[cfg(feature = "qa")]
    #[arg(long)]
    soak_seconds: Option<u64>,

    /// Write QA markdown report to file (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long)]
    qa_report: Option<PathBuf>,

    /// Capture headless screenshots for all 21 pages in dark + light/narrow key pages (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long)]
    qa_screenshots: Option<PathBuf>,

    /// Optional text scale factor (e.g. 1.25) for `--qa-audit` (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long)]
    qa_text_scale: Option<f64>,

    /// Audit fixture state ("populated" or "startup") for `--qa-audit` (`--features qa`).
    #[cfg(feature = "qa")]
    #[arg(long, default_value = "populated")]
    qa_scenario: String,
}

fn main() -> glib::ExitCode {
    asusius_sys::mem::configure_low_mem_allocator();
    let args = Args::parse();
    let renderer = apply_renderer_before_gtk_init();

    #[cfg(feature = "qa")]
    {
        if args.qa_audit {
            return asusius_gui::qa::run_qa_app(
                asusius_gui::qa::QaRunMode::Audit {
                    text_scale: args.qa_text_scale,
                    scenario: args.qa_scenario,
                },
                renderer,
                args.qa_report,
            );
        }
        if let Some(out_dir) = args.qa_screenshots {
            return asusius_gui::qa::run_qa_app(
                asusius_gui::qa::QaRunMode::Screenshots { out_dir },
                renderer,
                args.qa_report,
            );
        }
        if args.measure {
            return asusius_gui::qa::run_qa_app(
                asusius_gui::qa::QaRunMode::Measure,
                renderer,
                args.qa_report,
            );
        }
        if args.soak {
            return asusius_gui::qa::run_qa_app(
                asusius_gui::qa::QaRunMode::Soak {
                    sweeps: args.soak_sweeps,
                    duration_secs: args.soak_seconds,
                },
                renderer,
                args.qa_report,
            );
        }
    }

    let _ = renderer;
    let review_enabled = args.review
        || std::env::var("ASUSIUS_REVIEW")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let review_cfg = ReviewLaunchConfig {
        enabled: review_enabled,
        file: args.review_file,
    };
    let app = build_application_with_review(args.page, review_cfg);
    let empty: [&str; 0] = [];
    app.run_with_args(&empty)
}
