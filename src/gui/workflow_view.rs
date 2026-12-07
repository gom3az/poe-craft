//! Native `egui` views for Automated Multi-Step Crafting Workflows:
//! 1. Pre-Run Setup View (inventory Target/Donor item pointing via F9, orb & stash-tab check)
//! 2. Focused Active Workflow View (live step timeline, Donor/Target RecipeEngine telemetry,
//!    and interactive Benchcraft/Harvest/Veiled manual wait & verification gates).

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, ViewportCommand};

use crate::config::{
    is_atlas_orb, is_league_orb, orb_short_name, save_presets_config, stash_tab_display_name,
    stash_tab_short_name,
};
use crate::engine::RunStatus;
use crate::gui::{
    GuiPhase, PoeCraftApp, badge_button, danger_button, ghost_button, micro_pill, neutral_button,
    paint_left_accent, primary_button, rgb_to_c32, split_row, status_dot, status_pill,
};
use crate::workflow::{WorkflowCommand, WorkflowStepStatus};

// =========================================================================
// Pre-Run Automated Workflow Setup View
// =========================================================================

pub fn draw_workflow_setup_view(app: &mut PoeCraftApp, ctx: &egui::Context) {
    let t = app.theme;
    let c_bg = rgb_to_c32(t.bg);
    let c_hdr = rgb_to_c32(t.header_bg);
    let c_card = rgb_to_c32(t.surface_edit);
    let c_sel = rgb_to_c32(t.surface_hi);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);
    let err_hover_bg = Color32::from_rgba_unmultiplied(c_err.r(), c_err.g(), c_err.b(), 36);

    let (guide_opt, coords, phase, status_msg, shift_click, wait_currency, done_count, _start_pose) = {
        let st = app.state.lock().unwrap();
        let gid = st.workflow_setup_guide_id.clone().unwrap_or_default();
        let guide = st
            .guides_store
            .all_guides()
            .into_iter()
            .find(|g| g.id == gid);
        let done = guide
            .as_ref()
            .map(|g| st.guides_store.completed_count(g))
            .unwrap_or(0);
        (
            guide,
            st.coords.clone(),
            st.phase,
            st.status_msg.clone(),
            st.cfg.shift_click,
            st.cfg.wait_on_insufficient_currency,
            done,
            (),
        )
    };

    let Some(guide) = guide_opt else {
        app.state.lock().unwrap().workflow_setup_guide_id = None;
        return;
    };

    let needs_donor = guide.needs_donor_item();
    let req_orbs = guide.required_orbs();
    let missing_orbs: Vec<String> = match coords.as_ref() {
        Some(c) => c.missing_slots(req_orbs.iter().map(String::as_str)),
        None => req_orbs.clone(),
    };
    let has_target_pos = coords.is_some();
    let has_donor_pos = coords.as_ref().is_some_and(|c| c.donor_item_pos.is_some());
    let items_ready = has_target_pos && (!needs_donor || has_donor_pos);
    let all_ready = items_ready && missing_orbs.is_empty();
    let cap_key = app.opts.capture_key.to_ascii_uppercase();
    let tog_key = app.opts.toggle_key.to_ascii_uppercase();

    let mut act_back = false;
    let mut act_point_items = false;
    let mut act_cal_missing = false;
    let mut act_cal_currency_subtabs = false;
    let mut act_open_cal = false;
    let mut act_toggle_shift = false;
    let mut act_toggle_wait_currency = false;
    let mut act_start = false;
    let mut act_cancel_cap = false;
    let mut act_hide = false;
    let mut act_quit = false;

    egui::TopBottomPanel::top("wf_setup_top")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 8)),
        )
        .show(ctx, |ui| {
            split_row(
                ui,
                26.0,
                185.0,
                |ui| {
                    status_dot(
                        ui,
                        if phase == GuiPhase::Cal { c_ter } else { c_pri },
                        phase == GuiPhase::Cal,
                    );
                    let drag = ui.add(
                        egui::Label::new(
                            RichText::new("Automate Craft Setup")
                                .color(c_pri)
                                .size(13.0)
                                .strong(),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    ui.label(RichText::new("·").color(c_muted).size(12.0));
                    ui.add(
                        egui::Label::new(
                            RichText::new(&guide.title).color(c_txt).size(12.0).strong(),
                        )
                        .truncate(),
                    );
                    let gap_w = ui.available_width().max(8.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(gap_w, 22.0));
                    let gap_drag = ui.interact(rect, ui.id().with("wfs_drag"), egui::Sense::drag());
                    if gap_drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                },
                |ui| {
                    if ghost_button(ui, "×", c_muted, c_err, err_hover_bg).clicked() {
                        act_quit = true;
                    }
                    if ghost_button(ui, "–", c_muted, c_txt, c_sel).clicked() {
                        act_hide = true;
                    }
                    if phase == GuiPhase::Cal {
                        if danger_button(ui, "Cancel", c_err).clicked() {
                            act_cancel_cap = true;
                        }
                    } else if neutral_button(ui, "← Guide", c_txt).clicked() {
                        act_back = true;
                    }
                },
            );
        });

    egui::TopBottomPanel::bottom("wf_setup_bottom")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 8)),
        )
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                let start_lbl = if all_ready {
                    format!("▶ Start ({tog_key})")
                } else {
                    "▶ Start Anyway".into()
                };
                if primary_button(ui, &start_lbl, if all_ready { c_pri } else { c_warn }).clicked()
                {
                    act_start = true;
                }
                if badge_button(
                    ui,
                    if shift_click { "Shift: ON" } else { "Shift: OFF" },
                    if shift_click { c_sec } else { c_muted },
                    shift_click,
                )
                .on_hover_text("Hold Shift during consecutive same-orb rolls for 2–3× speed")
                .clicked()
                {
                    act_toggle_shift = true;
                }
                if badge_button(
                    ui,
                    if wait_currency {
                        "Restock Wait: ON"
                    } else {
                        "Restock Wait: OFF"
                    },
                    if wait_currency { c_ter } else { c_muted },
                    wait_currency,
                )
                .on_hover_text(
                    "When an orb runs out, pause in WAIT: RESTOCK until you refill and press F7 (OFF stops immediately)",
                )
                .clicked()
                {
                    act_toggle_wait_currency = true;
                }
                ui.separator();
                ui.label(
                    RichText::new("Navigation: manual (auto-nav disabled for safety)")
                        .color(c_muted)
                        .size(10.5),
                );
                let prog = format!("{}/{} done", done_count, guide.steps.len());
                ui.label(RichText::new(prog).color(c_muted).size(11.0));
            });
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(12, 10)),
        )
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("wf_setup_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Live F9 capture banner if capturing
                    if phase == GuiPhase::Cal {
                        let cap_resp = egui::Frame::NONE
                            .fill(c_card)
                            .stroke(Stroke::new(1.0, c_ter))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(
                                    RichText::new(&status_msg).color(c_ter).size(13.0).strong(),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Hover the item in your PoE inventory and press {cap_key} (Esc to cancel)"
                                    ))
                                    .color(c_muted)
                                    .size(11.0),
                                );
                            });
                        paint_left_accent(ui, cap_resp.response.rect, c_ter);
                        ui.add_space(8.0);
                    }

                    // 1. Inventory Items Pointing Card
                    let item_accent = if items_ready { c_sec } else { c_warn };
                    let item_resp = egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(1.0, c_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin {
                            left: 13,
                            right: 10,
                            top: 8,
                            bottom: 8,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                                ui.label(
                                    RichText::new(if needs_donor {
                                        "1. INVENTORY ITEMS (TARGET + DONOR MERGE)"
                                    } else {
                                        "1. INVENTORY ITEM (TARGET)"
                                    })
                                    .color(c_muted)
                                    .size(10.0)
                                    .strong(),
                                );
                                let btn_lbl = if needs_donor {
                                    format!("Point Both Items ({cap_key})")
                                } else {
                                    format!("Point Item ({cap_key})")
                                };
                                if primary_button(ui, &btn_lbl, c_pri)
                                    .on_hover_text(
                                        "Point at your inventory item(s) in Path of Exile using F9",
                                    )
                                    .clicked()
                                {
                                    act_point_items = true;
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
                                let tgt_txt = match coords.as_ref() {
                                    Some(c) => {
                                        format!("Target (Kept): {}, {}", c.item_pos.x, c.item_pos.y)
                                    }
                                    None => "Target (Kept): UNSET".into(),
                                };
                                micro_pill(
                                    ui,
                                    &tgt_txt,
                                    if has_target_pos { c_sec } else { c_warn },
                                    true,
                                );
                                if needs_donor {
                                    let don_txt = match coords
                                        .as_ref()
                                        .and_then(|c| c.donor_item_pos)
                                    {
                                        Some(p) => format!("Donor (Destroyed): {}, {}", p.x, p.y),
                                        None => "Donor (Destroyed): UNSET".into(),
                                    };
                                    micro_pill(
                                        ui,
                                        &don_txt,
                                        if has_donor_pos { c_sec } else { c_warn },
                                        true,
                                    );
                                }
                            });
                            if items_ready {
                                ui.add_space(3.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("✓ Reusing saved inventory coords")
                                            .color(c_muted)
                                            .size(10.5),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                    paint_left_accent(ui, item_resp.response.rect, item_accent);

                    ui.add_space(8.0);

                    // 2. Orbs & Optional Stash Tabs Readiness Card
                    let orbs_accent = if missing_orbs.is_empty() { c_sec } else { c_warn };
                    let orbs_resp = egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(1.0, c_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin {
                            left: 13,
                            right: 10,
                            top: 8,
                            bottom: 8,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new("2. REQUIRED ORBS & OPTIONAL STASH TABS")
                                    .color(c_muted)
                                    .size(10.0)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                                if !missing_orbs.is_empty()
                                    && primary_button(
                                        ui,
                                        &format!("Calibrate {} Missing", missing_orbs.len()),
                                        c_warn,
                                    )
                                    .clicked()
                                {
                                    act_cal_missing = true;
                                }
                                if neutral_button(ui, "Stash Tabs / Calibrate", c_txt).clicked() {
                                    act_open_cal = true;
                                }
                            });
                            ui.add_space(5.0);
                            if req_orbs.is_empty() {
                                ui.label(
                                    RichText::new("No automated orb coordinates required")
                                        .color(c_muted)
                                        .size(11.0),
                                );
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                                    for orb in &req_orbs {
                                        let ok = coords
                                            .as_ref()
                                            .is_some_and(|c| c.get_slot(orb).is_some());
                                        let tab_suffix = coords
                                            .as_ref()
                                            .and_then(|c| c.resolve_tab_for_orb(orb))
                                            .map(|tid| format!(" [{}]", stash_tab_short_name(tid)))
                                            .unwrap_or_default();
                                        let lbl = format!(
                                            "{} {}{}",
                                            if ok { "✓" } else { "!" },
                                            orb_short_name(orb),
                                            tab_suffix
                                        );
                                        micro_pill(
                                            ui,
                                            &lbl,
                                            if ok { c_sec } else { c_warn },
                                            !ok,
                                        );
                                    }
                                });
                            }
                            ui.add_space(5.0);
                            let needs_atlas = req_orbs.iter().any(|o| is_atlas_orb(o));
                            let needs_league = req_orbs.iter().any(|o| is_league_orb(o));
                            let needs_general = req_orbs
                                .iter()
                                .any(|o| !is_atlas_orb(o) && !is_league_orb(o) && o != "essence");
                            let has_atlas = coords.as_ref().is_some_and(|c| {
                                c.stash_tabs.contains_key("currency_atlas")
                                    || c.stash_tabs.contains_key("atlas")
                                    || c.stash_tabs.contains_key("currency_exotic")
                            });
                            let has_league = coords.as_ref().is_some_and(|c| {
                                c.stash_tabs.contains_key("currency_league")
                                    || c.stash_tabs.contains_key("league")
                            });
                            let has_general = coords.as_ref().is_some_and(|c| {
                                c.stash_tabs.contains_key("currency_general")
                                    || c.stash_tabs.contains_key("general")
                            });
                            let missing_subtabs = (needs_atlas && !has_atlas)
                                || (needs_league && !has_league)
                                || ((needs_atlas || needs_league) && needs_general && !has_general);

                            let tab_summary = match coords.as_ref() {
                                Some(c) if !c.stash_tabs.is_empty() => {
                                    let names: Vec<String> = c
                                        .stash_tabs
                                        .keys()
                                        .map(|k| stash_tab_display_name(k))
                                        .collect();
                                    format!("Auto Stash Tabs active: {}", names.join(" · "))
                                }
                                _ => "Stash tabs: none calibrated (uses currently open stash tab)"
                                    .into(),
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(tab_summary).color(c_muted).size(10.5),
                                )
                                .wrap(),
                            );
                            if missing_subtabs {
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            "Tip: This craft switches between Currency sub-tabs (General / Atlas / League).",
                                        )
                                        .color(c_warn)
                                        .size(10.5),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(3.0);
                                ui.horizontal_wrapped(|ui| {
                                    if badge_button(
                                        ui,
                                        &format!("Calibrate General/Atlas/League ({cap_key})"),
                                        c_ter,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        act_cal_currency_subtabs = true;
                                    }
                                });
                            }
                        });
                    paint_left_accent(ui, orbs_resp.response.rect, orbs_accent);

                    ui.add_space(8.0);

                    // 3. Pipeline Preview
                    egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(1.0, c_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new("3. PIPELINE STEPS")
                                    .color(c_muted)
                                    .size(10.0)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            for (i, step) in guide.steps.iter().enumerate() {
                                let badge = step
                                    .automation
                                    .as_ref()
                                    .map(|a| a.badge_label())
                                    .unwrap_or_else(|| "WAIT: MANUAL".into());
                                ui.horizontal(|ui| {
                                    micro_pill(ui, &format!("#{}", i + 1), c_pri, false);
                                    micro_pill(ui, &badge, c_ter, false);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&step.title).color(c_txt).size(11.5),
                                        )
                                        .truncate(),
                                    );
                                });
                            }
                        });
                });
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if phase == GuiPhase::Cal {
            act_cancel_cap = true;
        } else {
            act_back = true;
        }
    }

    if act_cancel_cap {
        app.stop_worker();
        app.set_hotkeys("idle");
        let mut st = app.state.lock().unwrap();
        st.phase = GuiPhase::Idle;
        st.status_msg = "Capture cancelled".into();
    }
    if act_back {
        app.state.lock().unwrap().workflow_setup_guide_id = None;
    }
    if act_point_items {
        app.start_capture_inventory_items(needs_donor);
    }
    if act_cal_missing {
        app.start_calibrate_slots(missing_orbs, false);
    }
    if act_cal_currency_subtabs {
        app.start_calibrate_currency_subtabs();
    }
    if act_open_cal {
        app.state.lock().unwrap().show_calibrate = true;
    }
    if act_toggle_shift {
        let mut st = app.state.lock().unwrap();
        st.cfg.shift_click = !st.cfg.shift_click;
        let _ = save_presets_config(&st.cfg, &st.presets_path);
    }
    if act_toggle_wait_currency {
        let mut st = app.state.lock().unwrap();
        st.cfg.wait_on_insufficient_currency = !st.cfg.wait_on_insufficient_currency;
        let _ = save_presets_config(&st.cfg, &st.presets_path);
    }
    if act_start {
        app.start_workflow(&guide.id);
    }
    if act_hide {
        app.sync_window_visibility(ctx, false);
    }
    if act_quit {
        let _ = app.ev_tx.send(crate::gui::GuiEvent::Quit);
        ctx.request_repaint();
    }
}

// =========================================================================
// Focused Active Automated Workflow View
// =========================================================================

#[allow(clippy::too_many_arguments)]
fn draw_compact_workflow_view(
    app: &mut PoeCraftApp,
    ctx: &egui::Context,
    phase: GuiPhase,
    wf: &crate::workflow::WorkflowLiveState,
) {
    let t = app.theme;
    let c_bg = rgb_to_c32(t.bg);
    let c_hdr = rgb_to_c32(t.header_bg);
    let c_sel = rgb_to_c32(t.surface_hi);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);
    let err_hover_bg = Color32::from_rgba_unmultiplied(c_err.r(), c_err.g(), c_err.b(), 36);
    let p_col = match phase {
        GuiPhase::Running => c_ter,
        GuiPhase::WaitingUser | GuiPhase::Paused | GuiPhase::Limit => c_warn,
        GuiPhase::Hit => c_sec,
        GuiPhase::Error => c_err,
        _ => c_pri,
    };
    let tog_key = app.opts.toggle_key.to_ascii_uppercase();

    let mut act_verify = false;
    let mut act_pause = false;
    let mut act_resume = false;
    let mut act_back = false;
    let mut act_expand = false;
    let mut act_hide = false;
    let mut act_quit = false;

    egui::TopBottomPanel::top("wf_compact_top")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(8, 6)),
        )
        .show(ctx, |ui| {
            split_row(
                ui,
                22.0,
                175.0,
                |ui| {
                    status_dot(
                        ui,
                        p_col,
                        matches!(phase, GuiPhase::Running | GuiPhase::WaitingUser),
                    );
                    let drag = ui.add(
                        egui::Label::new(
                            RichText::new(&wf.guide_title)
                                .color(c_txt)
                                .size(12.0)
                                .strong(),
                        )
                        .truncate()
                        .sense(egui::Sense::drag()),
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    let gap_w = ui.available_width().max(8.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(gap_w, 20.0));
                    let gap_drag = ui.interact(rect, ui.id().with("wfc_drag"), egui::Sense::drag());
                    if gap_drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                },
                |ui| {
                    if ghost_button(ui, "×", c_muted, c_err, err_hover_bg).clicked() {
                        act_quit = true;
                    }
                    if ghost_button(ui, "–", c_muted, c_txt, c_sel).clicked() {
                        act_hide = true;
                    }
                    if neutral_button(ui, "Expand", c_pri)
                        .on_hover_text("Show full Auto Craft view")
                        .clicked()
                    {
                        act_expand = true;
                    }
                    status_pill(
                        ui,
                        phase.label(),
                        p_col,
                        matches!(phase, GuiPhase::Running | GuiPhase::WaitingUser),
                    );
                },
            );
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(10, 8)),
        )
        .show(ctx, |ui| {
            let total = wf.steps.len().max(1);
            let done_n = wf
                .steps
                .iter()
                .filter(|s| s.status == WorkflowStepStatus::Done)
                .count();
            let frac = (done_n as f32 / total as f32).clamp(0.0, 1.0);
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_height(4.0)
                    .fill(p_col),
            );
            ui.add_space(6.0);

            let active_step = wf
                .current_step_idx
                .and_then(|idx| wf.steps.get(idx))
                .map(|s| format!("[{}/{}] {}", s.index + 1, total, s.title))
                .unwrap_or_else(|| format!("Steps: {done_n}/{total}"));
            let spent_str: String = wf
                .spent
                .iter()
                .filter(|(_, count)| **count > 0)
                .map(|(orb, count)| format!("{} {}", count, orb_short_name(orb)))
                .collect::<Vec<_>>()
                .join(" · ");
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.add(egui::Label::new(RichText::new(active_step).color(c_txt).size(11.5).strong()).truncate());
                ui.label(RichText::new(format!("Rolls: {}", wf.rolls)).color(c_muted).size(11.0));
                if !spent_str.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&spent_str).color(c_warn).size(11.0)).truncate());
                }
            });
            ui.add_space(3.0);

            let status_line = wf
                .manual_prompt
                .as_ref()
                .map(|p| p.title.as_str())
                .unwrap_or(wf.status_msg.as_str());
            ui.add(egui::Label::new(RichText::new(status_line).color(c_muted).size(11.0)).truncate());
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if phase == GuiPhase::WaitingUser {
                    if primary_button(ui, &format!("✓ Continue ({tog_key})"), c_sec).clicked() {
                        act_verify = true;
                    }
                    if danger_button(ui, "Stop & Back", c_err).clicked() {
                        act_back = true;
                    }
                } else if phase == GuiPhase::Running {
                    if primary_button(ui, &format!("Pause ({tog_key})"), c_warn).clicked() {
                        act_pause = true;
                    }
                    if danger_button(ui, "Stop & Back", c_err).clicked() {
                        act_back = true;
                    }
                } else {
                    if primary_button(ui, &format!("Resume ({tog_key})"), c_pri).clicked() {
                        act_resume = true;
                    }
                    if neutral_button(ui, "Back", c_txt).clicked() {
                        act_back = true;
                    }
                }
            });
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if matches!(phase, GuiPhase::Running | GuiPhase::WaitingUser) {
            act_pause = true;
        } else {
            act_back = true;
        }
    }
    if act_expand {
        app.state.lock().unwrap().compact_craft_view = false;
    }
    if act_verify {
        app.send_workflow_command(WorkflowCommand::VerifyAndContinue);
    }
    if act_pause {
        app.send_workflow_command(WorkflowCommand::Abort);
        app.worker_stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if act_back {
        app.send_workflow_command(WorkflowCommand::Abort);
        app.stop_worker();
        let mut st = app.state.lock().unwrap();
        st.workflow_live = None;
        st.compact_craft_view = false;
        if matches!(st.phase, GuiPhase::Running | GuiPhase::WaitingUser) {
            st.phase = GuiPhase::Paused;
        }
    }
    if act_resume {
        let gid = wf.guide_id.clone();
        app.start_workflow(&gid);
    }
    if act_hide {
        app.sync_window_visibility(ctx, false);
    }
    if act_quit {
        let _ = app.ev_tx.send(crate::gui::GuiEvent::Quit);
        ctx.request_repaint();
    }
}

pub fn draw_workflow_active_view(app: &mut PoeCraftApp, ctx: &egui::Context) {
    let t = app.theme;
    let c_bg = rgb_to_c32(t.bg);
    let c_hdr = rgb_to_c32(t.header_bg);
    let c_card = rgb_to_c32(t.surface_edit);
    let c_sel = rgb_to_c32(t.surface_hi);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);
    let err_hover_bg = Color32::from_rgba_unmultiplied(c_err.r(), c_err.g(), c_err.b(), 36);

    let (phase, compact, wf_opt) = {
        let st = app.state.lock().unwrap();
        (st.phase, st.compact_craft_view, st.workflow_live.clone())
    };
    let Some(wf) = wf_opt else {
        return;
    };
    if compact {
        draw_compact_workflow_view(app, ctx, phase, &wf);
        return;
    }

    let p_col = match phase {
        GuiPhase::Running => c_ter,
        GuiPhase::WaitingUser => c_warn,
        GuiPhase::Hit => c_sec,
        GuiPhase::Error => c_err,
        GuiPhase::Paused | GuiPhase::Limit => c_warn,
        _ => c_pri,
    };
    let tog_key = app.opts.toggle_key.to_ascii_uppercase();

    let mut act_verify = false;
    let mut act_confirm = false;
    let mut act_skip = false;
    let mut act_restart_step: Option<usize> = None;
    let mut act_restart_from_stopped: Option<usize> = None;
    let mut act_pause = false;
    let mut act_resume = false;
    let mut act_back = false;
    let mut act_compact = false;
    let mut act_hide = false;
    let mut act_quit = false;

    egui::TopBottomPanel::top("wf_active_top")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 8)),
        )
        .show(ctx, |ui| {
            split_row(
                ui,
                26.0,
                265.0,
                |ui| {
                    status_dot(
                        ui,
                        p_col,
                        matches!(phase, GuiPhase::Running | GuiPhase::WaitingUser),
                    );
                    let drag = ui.add(
                        egui::Label::new(
                            RichText::new("Auto Craft").color(c_pri).size(13.0).strong(),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    ui.label(RichText::new("·").color(c_muted).size(12.0));
                    ui.add(
                        egui::Label::new(
                            RichText::new(&wf.guide_title)
                                .color(c_txt)
                                .size(12.0)
                                .strong(),
                        )
                        .truncate(),
                    );
                    let gap_w = ui.available_width().max(8.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(gap_w, 22.0));
                    let gap_drag = ui.interact(rect, ui.id().with("wfa_drag"), egui::Sense::drag());
                    if gap_drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                },
                |ui| {
                    if ghost_button(ui, "×", c_muted, c_err, err_hover_bg).clicked() {
                        act_quit = true;
                    }
                    if ghost_button(ui, "–", c_muted, c_txt, c_sel).clicked() {
                        act_hide = true;
                    }
                    status_pill(
                        ui,
                        phase.label(),
                        p_col,
                        matches!(phase, GuiPhase::Running | GuiPhase::WaitingUser),
                    );
                    if neutral_button(ui, "Compact", c_muted)
                        .on_hover_text("Switch to compact HUD overlay")
                        .clicked()
                    {
                        act_compact = true;
                    }
                },
            );
        });

    egui::TopBottomPanel::bottom("wf_active_bottom")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 8)),
        )
        .show(ctx, |ui| {
            let is_restock = wf
                .manual_prompt
                .as_ref()
                .is_some_and(|p| p.kind == crate::workflow::ManualStepKind::Restock);
            let is_merge_or_elevate = wf.manual_prompt.as_ref().is_some_and(|p| {
                p.kind == crate::workflow::ManualStepKind::Dominance && p.title.contains("Merge")
            });
            let is_confirm = wf
                .manual_prompt
                .as_ref()
                .is_some_and(|p| p.awaiting_confirm);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                let can_reroll_donor = wf
                    .donor_roll_pos
                    .filter(|&p| wf.current_step_idx.is_some_and(|c| p < c));
                let can_reroll_target = wf
                    .target_roll_pos
                    .filter(|&p| wf.current_step_idx.is_some_and(|c| p < c));
                if phase == GuiPhase::WaitingUser {
                    if is_confirm {
                        if primary_button(ui, &format!("✓ Confirm Craft ({tog_key})"), c_sec)
                            .clicked()
                        {
                            act_confirm = true;
                        }
                        if neutral_button(ui, "Cancel — Do It Manually", c_warn).clicked() {
                            act_skip = true;
                        }
                    } else {
                        let (verify_lbl, skip_lbl) = if is_restock {
                            (format!("✓ Restocked — Resume ({tog_key})"), None)
                        } else if is_merge_or_elevate {
                            (format!("✓ Verify & Merge ({tog_key})"), Some("Merge Now →"))
                        } else {
                            (format!("✓ Verify & Next ({tog_key})"), Some("Skip Check →"))
                        };
                        if primary_button(ui, &verify_lbl, c_sec).clicked() {
                            act_verify = true;
                        }
                        if let Some(slbl) = skip_lbl
                            && neutral_button(ui, slbl, c_warn).clicked()
                        {
                            act_skip = true;
                        }
                    }
                    if !is_restock && !is_confirm {
                        if let Some(p) = can_reroll_donor
                            && neutral_button(ui, "↺ Re-Roll Donor", c_ter).clicked()
                        {
                            act_restart_step = Some(p);
                        }
                        if let Some(p) = can_reroll_target
                            && neutral_button(ui, "↺ Re-Roll Target", c_ter).clicked()
                        {
                            act_restart_step = Some(p);
                        }
                    }
                    if neutral_button(ui, "↺ Start Over", c_warn).clicked() {
                        act_restart_step = Some(0);
                    }
                    if danger_button(ui, "Stop", c_err).clicked() {
                        act_pause = true;
                    }
                } else if phase == GuiPhase::Running {
                    if primary_button(ui, &format!("Pause ({tog_key})"), c_warn).clicked() {
                        act_pause = true;
                    }
                    if danger_button(ui, "Stop & Back", c_err).clicked() {
                        act_pause = true;
                        act_back = true;
                    }
                } else {
                    if wf.finished_status != Some(RunStatus::Hit)
                        && primary_button(ui, &format!("Resume ({tog_key})"), c_pri).clicked()
                    {
                        act_resume = true;
                    }
                    if let Some(p) = can_reroll_donor
                        && neutral_button(ui, "↺ Re-Roll Donor", c_ter).clicked()
                    {
                        act_restart_from_stopped = Some(p);
                    }
                    if let Some(p) = can_reroll_target
                        && neutral_button(ui, "↺ Re-Roll Target", c_ter).clicked()
                    {
                        act_restart_from_stopped = Some(p);
                    }
                    if neutral_button(ui, "↺ Start Over", c_warn).clicked() {
                        act_restart_from_stopped = Some(0);
                    }
                    if neutral_button(ui, "Back to Guide", c_txt).clicked() {
                        act_back = true;
                    }
                }
            });
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(12, 10)),
        )
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("wf_active_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {

                    // Interactive Manual Wait Card (prominently shown when Benchcraft / Harvest / Veiled step awaits user)
                    if let Some(ref prompt) = wf.manual_prompt {
                        let wait_resp = egui::Frame::NONE
                            .fill(Color32::from_rgb(28, 25, 19))
                            .stroke(Stroke::new(1.0, c_warn))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin {
                                left: 13,
                                right: 10,
                                top: 8,
                                bottom: 8,
                            })
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                let step_pos = wf.steps.iter().position(|s| s.index == prompt.step_idx);
                                let total = wf.steps.len();
                                let next_title = step_pos
                                    .and_then(|p| wf.steps.get(p + 1))
                                    .map(|s| s.title.as_str());
                                ui.horizontal_wrapped(|ui| {
                                    micro_pill(ui, prompt.kind.badge(), c_warn, true);
                                    micro_pill(ui, prompt.slot.tag(), c_ter, false);
                                    if let Some(pos) = step_pos {
                                        micro_pill(ui, &format!("Step {}/{}", pos + 1, total), c_muted, false);
                                    }
                                    ui.label(
                                        RichText::new(&prompt.title)
                                            .color(c_txt)
                                            .size(12.5)
                                            .strong(),
                                    );
                                });
                                if let Some(next) = next_title {
                                    ui.label(
                                        RichText::new(format!("Next after this: {next}"))
                                            .color(c_muted)
                                            .size(10.0),
                                    );
                                }
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("Do this now")
                                        .color(c_warn)
                                        .size(10.5)
                                        .strong(),
                                );
                                ui.add_space(2.0);
                                for (line_idx, raw) in prompt.detail.lines().enumerate() {
                                    let line = raw.trim_end();
                                    if line.trim().is_empty() {
                                        ui.add_space(4.0);
                                        continue;
                                    }
                                    let leading = line.chars().take_while(|c| *c == ' ').count();
                                    let trimmed = line.trim_start();
                                    let indent = ((leading as f32) / 2.0) * 28.0;
                                    let is_header = trimmed.starts_with("Option ")
                                        || trimmed.starts_with("When ready:")
                                        || trimmed.starts_with("Before ")
                                        || (trimmed.ends_with(':') && indent == 0.0);
                                    let color = if is_header {
                                        Color32::from_rgb(245, 235, 210)
                                    } else {
                                        Color32::from_rgb(220, 224, 232)
                                    };
                                    let size = if is_header { 11.5 } else { 11.0 };
                                    let mut text = RichText::new(trimmed).color(color).size(size);
                                    if is_header {
                                        text = text.strong();
                                    }
                                    if indent > 0.0 {
                                        ui.scope(|ui| {
                                            ui.spacing_mut().indent = indent;
                                            ui.indent(egui::Id::new(("wf_prompt", prompt.step_idx, line_idx)), |ui| {
                                                ui.add(egui::Label::new(text).wrap());
                                            });
                                        });
                                    } else {
                                        ui.add(egui::Label::new(text).wrap());
                                    }
                                }
                                if let Some(ref reason) = prompt.fallback_reason {
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("Automation paused: {reason}"))
                                                .color(c_warn)
                                                .size(11.0)
                                                .strong(),
                                        )
                                        .wrap(),
                                    );
                                }
                                if let Some(ref tip) = prompt.tip {
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("TIP: {tip}"))
                                                .color(Color32::from_rgb(235, 210, 165))
                                                .size(11.0),
                                        )
                                        .wrap(),
                                    );
                                }
                                if !prompt.checklist.is_empty() {
                                    ui.add_space(5.0);
                                    ui.label(
                                        RichText::new("Checks before continuing")
                                            .color(c_muted)
                                            .size(9.5)
                                            .strong(),
                                    );
                                    for item_lbl in &prompt.checklist {
                                        ui.label(
                                            RichText::new(format!("  • {item_lbl}"))
                                                .color(c_txt)
                                                .size(11.0),
                                        );
                                    }
                                }
                                if let Some(ref rep) = prompt.last_report {
                                    ui.add_space(4.0);
                                    let summary = if rep.passed {
                                        "Ready to continue".to_string()
                                    } else {
                                        format!("Not ready: {} check(s) failed", rep.failed_items.len())
                                    };
                                    ui.label(
                                        RichText::new(summary)
                                            .color(if rep.passed { c_sec } else { c_err })
                                            .size(11.0)
                                            .strong(),
                                    );
                                    for p in &rep.passed_items {
                                        ui.label(
                                            RichText::new(format!("  ✓ {p}"))
                                                .color(c_sec)
                                                .size(11.0),
                                        );
                                    }
                                    for f in &rep.failed_items {
                                        ui.label(
                                            RichText::new(format!("  ✗ {f}"))
                                                .color(c_err)
                                                .size(11.0)
                                                .strong(),
                                        );
                                    }
                                } else if let Some(ref err) = prompt.last_error {
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(err).color(c_err).size(11.5).strong(),
                                        )
                                        .wrap(),
                                    );
                                }
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("When done: click Verify & Continue (or press F7).")
                                        .color(c_muted)
                                        .size(10.0),
                                );
                            });
                        paint_left_accent(ui, wait_resp.response.rect, c_warn);
                        ui.add_space(8.0);
                    }

                    // Live Telemetry + Status Card
                    let status_resp = egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(p_col.r(), p_col.g(), p_col.b(), 100),
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin {
                            left: 13,
                            right: 10,
                            top: 7,
                            bottom: 7,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                micro_pill(ui, wf.active_slot.tag(), c_pri, true);
                                if wf.shift_click_enabled {
                                    micro_pill(ui, "SHIFT-FAST", c_sec, false);
                                }
                                if let Some(ref tab) = wf.active_tab_label {
                                    micro_pill(ui, &format!("TAB: {tab}"), c_ter, false);
                                }
                                micro_pill(
                                    ui,
                                    &format!(
                                        "{} rolls · {:.1}/s · {:.1}s",
                                        wf.rolls, wf.rate, wf.elapsed_s
                                    ),
                                    c_muted,
                                    false,
                                );
                                let spent = wf.format_spent();
                                if spent != "0 orbs" {
                                    micro_pill(ui, &spent, c_warn, false);
                                }
                            });
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&wf.status_msg)
                                        .color(p_col)
                                        .size(12.0)
                                        .strong(),
                                )
                                .wrap(),
                            );
                            if !wf.item_name.is_empty() {
                                ui.add_space(3.0);
                                ui.label(
                                    RichText::new(&wf.item_name)
                                        .color(c_warn)
                                        .size(11.5)
                                        .strong(),
                                );
                            }
                            for ln in wf.mod_lines.iter().take(4) {
                                ui.label(RichText::new(format!("• {ln}")).color(c_txt).size(11.0));
                            }
                        });
                    paint_left_accent(ui, status_resp.response.rect, p_col);

                    ui.add_space(8.0);

                    // Compact Step Timeline
                    egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(1.0, c_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new("WORKFLOW TIMELINE")
                                    .color(c_muted)
                                    .size(9.5)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            for s in &wf.steps {
                                let (icon, col) = match s.status {
                                    WorkflowStepStatus::Done => ("✓", c_sec),
                                    WorkflowStepStatus::Running => ("●", c_ter),
                                    WorkflowStepStatus::WaitingForUser => ("⏸", c_warn),
                                    WorkflowStepStatus::Skipped => ("↷", c_muted),
                                    WorkflowStepStatus::Error => ("✗", c_err),
                                    WorkflowStepStatus::Pending => ("○", c_muted),
                                };
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(icon).color(col).size(12.0).strong());
                                    micro_pill(
                                        ui,
                                        &s.badge,
                                        col,
                                        matches!(
                                            s.status,
                                            WorkflowStepStatus::Running
                                                | WorkflowStepStatus::WaitingForUser
                                        ),
                                    );
                                    let mut rt =
                                        RichText::new(format!("{}. {}", s.index + 1, s.title))
                                            .color(if s.status == WorkflowStepStatus::Done {
                                                c_muted
                                            } else {
                                                c_txt
                                            })
                                            .size(11.5);
                                    if s.status == WorkflowStepStatus::Done {
                                        rt = rt.strikethrough();
                                    }
                                    ui.add(egui::Label::new(rt).truncate());
                                });
                            }
                        });
                });
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if matches!(phase, GuiPhase::Running | GuiPhase::WaitingUser) {
            act_pause = true;
        } else {
            act_back = true;
        }
    }

    if act_verify {
        app.send_workflow_command(WorkflowCommand::VerifyAndContinue);
    }
    if act_confirm {
        app.send_workflow_command(WorkflowCommand::Confirm);
    }
    if act_skip {
        app.send_workflow_command(WorkflowCommand::SkipAndContinue);
    }
    if let Some(pos) = act_restart_step {
        app.send_workflow_command(WorkflowCommand::RestartFromStep(pos));
    }
    if let Some(pos) = act_restart_from_stopped {
        let gid = wf.guide_id.clone();
        app.restart_workflow_from_pos(&gid, pos);
    }
    if act_compact {
        app.state.lock().unwrap().compact_craft_view = true;
    }
    if act_pause {
        app.send_workflow_command(WorkflowCommand::Abort);
        app.worker_stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if act_back {
        app.send_workflow_command(WorkflowCommand::Abort);
        app.stop_worker();
        let mut st = app.state.lock().unwrap();
        st.workflow_live = None;
        st.compact_craft_view = false;
        if matches!(st.phase, GuiPhase::Running | GuiPhase::WaitingUser) {
            st.phase = GuiPhase::Paused;
        }
    }
    if act_resume {
        let gid = wf.guide_id.clone();
        app.start_workflow(&gid);
    }
    if act_hide {
        app.sync_window_visibility(ctx, false);
    }
    if act_quit {
        let _ = app.ev_tx.send(crate::gui::GuiEvent::Quit);
        ctx.request_repaint();
    }
}
