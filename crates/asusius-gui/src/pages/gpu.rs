// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! GPU Mode switcher (`supergfxd` Hybrid / Integrated / AsusMuxDgpu) + wake culprits.

use std::rc::Rc;

use asusius_core::models::GpuMode;
use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, clear_pref_group_rows, confirm_dialog, esc, pill_label, prefs_scroll_page,
    set_pill_tone, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;

pub struct GpuPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    current_row: adw::ActionRow,
    current_pill: gtk4::Label,
    dgpu_pill: gtk4::Label,
    modes_grp: adw::PreferencesGroup,
    mode_rows: Vec<gtk4::Widget>,
    culprits_grp: adw::PreferencesGroup,
    culprit_rows: Vec<gtk4::Widget>,
}

impl GpuPage {
    pub fn new(ctx: PageContext) -> Self {
        let status_grp = adw::PreferencesGroup::new();
        status_grp.set_title("Switchable Graphics (supergfxd)");
        let refresh_btn = action_button("Refresh", "", Some("view-refresh-symbolic"));
        let hub_r = Rc::clone(&ctx.hub);
        refresh_btn.connect_clicked(move |_| hub_r.send(GuiCommand::FetchGpuStatus));
        status_grp.set_header_suffix(Some(&refresh_btn));

        let current_row = adw::ActionRow::new();
        current_row.set_title("Active GPU Mode");
        current_row.set_subtitle("Querying supergfxd…");
        let dgpu_pill = pill_label("–", "dim");
        let current_pill = pill_label("Unknown", "dim");
        current_row.add_suffix(&dgpu_pill);
        current_row.add_suffix(&current_pill);
        status_grp.add(&current_row);

        let modes_grp = adw::PreferencesGroup::new();
        modes_grp.set_title("Available Modes");
        modes_grp.set_description(Some(
            "Changing GPU mode usually requires logging out or rebooting.",
        ));

        let culprits_grp = adw::PreferencesGroup::new();
        culprits_grp.set_title("dGPU Wake Diagnostics");
        let scan_btn = action_button("Scan Culprits", "", Some("edit-find-symbolic"));
        let hub_s = Rc::clone(&ctx.hub);
        scan_btn.connect_clicked(move |_| hub_s.send(GuiCommand::FetchDgpuCulprits));
        culprits_grp.set_header_suffix(Some(&scan_btn));

        Self {
            root: prefs_scroll_page(&[&status_grp, &modes_grp, &culprits_grp]),
            ctx,
            current_row,
            current_pill,
            dgpu_pill,
            modes_grp,
            mode_rows: Vec::new(),
            culprits_grp,
            culprit_rows: Vec::new(),
        }
    }
}

fn describe_mode(m: GpuMode) -> (&'static str, &'static str) {
    match m {
        GpuMode::Hybrid => (
            "Hybrid",
            "Integrated graphics drive the desktop; dGPU wakes on demand for offload/CUDA.",
        ),
        GpuMode::Integrated => (
            "Integrated",
            "Powers off NVIDIA discrete GPU completely for maximum battery endurance.",
        ),
        GpuMode::Vfio => (
            "VFIO",
            "Reserves the discrete GPU for PCI passthrough to a virtual machine.",
        ),
        GpuMode::AsusEgpu => (
            "ASUS eGPU",
            "Routes graphics output to a connected ASUS XG Mobile eGPU.",
        ),
        GpuMode::NvidiaNoModeset => (
            "NVIDIA (No Modeset)",
            "Discrete NVIDIA active without KMS framebuffer modesetting.",
        ),
        GpuMode::AsusMuxDgpu => (
            "Dedicated MUX (dGPU)",
            "Bypasses iGPU Optimus copy via hardware MUX for lowest display latency.",
        ),
        GpuMode::None => ("None", "No switchable GPU mode selected."),
    }
}

impl PageWidget for GpuPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx.hub.send(GuiCommand::FetchGpuStatus);
        self.ctx.hub.send(GuiCommand::FetchDgpuCulprits);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        let p = snap.dgpu.power_state.as_deref().unwrap_or("–");
        set_pill_tone(
            &self.dgpu_pill,
            p,
            if p == "D3cold" { "ok" } else { "warn" },
        );
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::GpuStatusLoaded(res) => match res {
                Ok(st) => {
                    set_pill_tone(&self.current_pill, st.mode.as_str(), "ok");
                    let pending = match (&st.pending_mode, &st.pending_action) {
                        (Some(m), Some(a)) => format!("Pending: {} ({a:?})", m.as_str()),
                        _ => format!("Active: {}", st.mode.as_str()),
                    };
                    self.current_row.set_subtitle(&esc(&pending));
                    clear_pref_group_rows(&self.modes_grp, &mut self.mode_rows);
                    for &m in &st.supported {
                        let (title, sub) = describe_mode(m);
                        let r = adw::ActionRow::new();
                        r.set_title(title);
                        r.set_subtitle(sub);
                        r.set_subtitle_lines(0);
                        let is_active = m == st.mode;
                        let btn = action_button(
                            if is_active { "Active" } else { "Switch" },
                            if is_active { "" } else { "suggested-action" },
                            None,
                        );
                        btn.set_sensitive(!is_active);
                        let ctx_c = self.ctx.clone();
                        btn.connect_clicked(move |_| {
                            let hub = Rc::clone(&ctx_c.hub);
                            confirm_dialog(
                                &ctx_c.window,
                                &format!("Switch GPU mode to {title}?"),
                                "supergfxd may require logging out or rebooting before the new mode takes effect.",
                                "Switch Mode",
                                false,
                                move || hub.send(GuiCommand::SetGpuMode(m)),
                            );
                        });
                        r.add_suffix(&btn);
                        let w: gtk4::Widget = r.upcast();
                        self.modes_grp.add(&w);
                        self.mode_rows.push(w);
                    }
                }
                Err(e) => {
                    set_pill_tone(&self.current_pill, "Unavailable", "dim");
                    self.current_row.set_subtitle(&esc(e));
                }
            },
            GuiEvent::DgpuCulpritsLoaded(rep) => {
                clear_pref_group_rows(&self.culprits_grp, &mut self.culprit_rows);
                if rep.culprits.is_empty() {
                    let r = adw::ActionRow::new();
                    r.set_title("No active wake culprits");
                    r.set_subtitle(&esc(&rep.note));
                    let w: gtk4::Widget = r.upcast();
                    self.culprits_grp.add(&w);
                    self.culprit_rows.push(w);
                } else {
                    for c in rep.culprits.iter().take(12) {
                        let r = adw::ActionRow::new();
                        r.set_title(&esc(&format!("{} (PID {})", c.name, c.pid)));
                        r.set_subtitle(&esc(&c.reason));
                        r.add_suffix(&pill_label(
                            &format!("~{:.1} W", c.estimated_penalty_w),
                            "warn",
                        ));
                        let w: gtk4::Widget = r.upcast();
                        self.culprits_grp.add(&w);
                        self.culprit_rows.push(w);
                    }
                }
            }
            _ => {}
        }
    }
}
