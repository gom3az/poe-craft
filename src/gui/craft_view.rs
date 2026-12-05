//! Main crafting view (Mods | Sockets | Recipes), Focused Active Craft view,
//! and Centralized Calibration panel for the native `egui` GUI.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, ViewportCommand};

use crate::config::{
    DEFAULT_STASH_TABS, DELAY_CHOICES, GUI_TABS, MAX_ROLLS_CHOICES, Preset,
    default_parent_for_stash_tab, default_target, orb_short_name, required_orb_slots,
    save_presets_config, save_profile, stash_tab_display_name, tab_label,
};
use crate::gui::{
    GuiPhase, PoeCraftApp, UiTone, badge_button, danger_button, ghost_button, micro_pill,
    neutral_button, paint_left_accent, primary_button, rgb_to_c32, split_row, status_dot,
    status_pill, tone_color,
};
use crate::parser::CurrencyKind;
use crate::recipe::load_recipes;
use crate::workflow::ItemSlot;

const ROW_H: f32 = 24.0;

const STANDARD_CAL_SLOTS: &[&str] = &[
    "alt",
    "aug",
    "transmute",
    "regal",
    "exalt",
    "annul",
    "chaos",
    "alch",
    "scour",
    "essence",
    "chromatic",
    "fusing",
    "jeweller",
    "chance",
    "divine",
];

const ENDGAME_CAL_SLOTS: &[&str] = &[
    "awakener",
    "hunter_exalt",
    "redeemer_exalt",
    "warlord_exalt",
    "crusader_exalt",
    "dominance",
    "veiled",
    "enkindling",
    "eldritch_chaos",
    "eldritch_exalt",
    "eldritch_annul",
];

// =========================================================================
// Focused Active Craft View (hides crafting list once a craft starts)
// =========================================================================

pub fn draw_active_craft_view(app: &mut PoeCraftApp, ctx: &egui::Context) {
    let t = app.theme;
    let c_bg = rgb_to_c32(t.bg);
    let c_hdr = rgb_to_c32(t.header_bg);
    let c_card = rgb_to_c32(t.surface_edit);
    let c_sel = rgb_to_c32(t.surface_hi);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);
    let err_hover_bg = Color32::from_rgba_unmultiplied(c_err.r(), c_err.g(), c_err.b(), 36);

    let (
        phase,
        title,
        goal,
        item_name,
        rolls,
        max_rolls,
        rate,
        elapsed_s,
        spent,
        msg,
        mod_lines,
        waiting_currency,
    ) = {
        let st = app.state.lock().unwrap();
        (
            st.phase,
            st.active_craft_title.clone(),
            st.active_craft_goal.clone(),
            st.active_craft_item_name.clone(),
            st.rolls,
            st.cfg.max_rolls,
            st.rate,
            st.elapsed_s,
            st.spent_summary.clone(),
            st.status_msg.clone(),
            st.mod_lines.clone(),
            st.waiting_currency.clone(),
        )
    };

    let p_col = phase_color(phase, t);
    let mut act_pause = false;
    let mut act_resume = false;
    let mut act_back = false;
    let mut act_hide = false;
    let mut act_quit = false;

    // Top bar
    egui::TopBottomPanel::top("active_craft_top")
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
                    status_dot(ui, p_col, phase == GuiPhase::Running);
                    let drag = ui.add(
                        egui::Label::new(
                            RichText::new("Active Craft")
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
                        egui::Label::new(RichText::new(&title).color(c_txt).size(12.5).strong())
                            .truncate(),
                    );
                    let gap_w = ui.available_width().max(8.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(gap_w, 22.0));
                    let gap_drag = ui.interact(rect, ui.id().with("ac_drag"), egui::Sense::drag());
                    if gap_drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                },
                |ui| {
                    if ghost_button(ui, "×", c_muted, c_err, err_hover_bg)
                        .on_hover_text("Quit PoE Craft")
                        .clicked()
                    {
                        act_quit = true;
                    }
                    if ghost_button(ui, "–", c_muted, c_txt, c_sel)
                        .on_hover_text("Minimize to tray")
                        .clicked()
                    {
                        act_hide = true;
                    }
                    status_pill(ui, phase.label(), p_col, phase == GuiPhase::Running);
                },
            );
        });

    // Bottom action controls
    let tog_key = app.opts.toggle_key.to_ascii_uppercase();
    egui::TopBottomPanel::bottom("active_craft_bottom")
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
                if phase == GuiPhase::Running {
                    if primary_button(ui, &format!("Pause ({tog_key})"), c_warn).clicked() {
                        act_pause = true;
                    }
                    if danger_button(ui, "Stop & Back", c_err).clicked() {
                        act_pause = true;
                        act_back = true;
                    }
                } else if phase == GuiPhase::WaitingUser {
                    if primary_button(ui, &format!("✓ Restocked — Resume ({tog_key})"), c_sec)
                        .clicked()
                    {
                        act_resume = true;
                    }
                    if neutral_button(ui, "Back to Crafts", c_txt).clicked() {
                        act_back = true;
                    }
                } else {
                    if primary_button(ui, &format!("Resume ({tog_key})"), c_pri).clicked() {
                        act_resume = true;
                    }
                    if neutral_button(ui, "Back to Crafts", c_txt).clicked() {
                        act_back = true;
                    }
                }
            });
        });

    // Central focused craft display
    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(12, 10)),
        )
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("active_craft_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if phase == GuiPhase::WaitingUser
                        && let Some((ref orb_name, ref detail)) = waiting_currency
                    {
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
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                                    micro_pill(ui, "WAIT: RESTOCK", c_warn, true);
                                    ui.label(
                                        RichText::new(format!("Insufficient Currency: {orb_name}"))
                                            .color(c_txt)
                                            .size(12.5)
                                            .strong(),
                                    );
                                });
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "{detail}\nRestock {orb_name} in your stash, then press {tog_key} or click '✓ Restocked — Resume'."
                                        ))
                                        .color(Color32::from_rgb(220, 224, 232))
                                        .size(11.0),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(3.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            "Safe to trade / use Faustus while paused — cursor stays idle until you resume.",
                                        )
                                        .color(Color32::from_rgb(235, 210, 165))
                                        .size(10.5),
                                    )
                                    .wrap(),
                                );
                            });
                        paint_left_accent(ui, wait_resp.response.rect, c_warn);
                        ui.add_space(8.0);
                    }
                    // Goal banner with left emerald accent stripe
                    let goal_resp = egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(1.0, c_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin {
                            left: 13,
                            right: 10,
                            top: 7,
                            bottom: 7,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new("CRAFT GOAL")
                                    .color(c_muted)
                                    .size(9.5)
                                    .strong(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(if goal.is_empty() {
                                        title.as_str()
                                    } else {
                                        goal.as_str()
                                    })
                                    .color(c_txt)
                                    .size(12.5),
                                )
                                .wrap(),
                            );
                        });
                    paint_left_accent(ui, goal_resp.response.rect, c_pri);

                    ui.add_space(8.0);

                    // Live 2-column metrics strip
                    let roll_frac = if max_rolls > 0 {
                        (rolls as f32 / max_rolls as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    ui.columns(2, |cols| {
                        stat_card(
                            &mut cols[0],
                            "STEPS / ROLLS",
                            &format!("{rolls} / {max_rolls}"),
                            c_txt,
                            Some((roll_frac, if roll_frac >= 0.8 { c_warn } else { c_pri })),
                            t,
                        );
                        stat_card(
                            &mut cols[1],
                            "SPEED / TIME",
                            &format!("{rate:.1}/s  ·  {elapsed_s:.1}s"),
                            c_pri,
                            None,
                            t,
                        );
                    });

                    ui.add_space(7.0);

                    // Standalone full-width Orbs Spent card (never truncated)
                    let spent_resp = egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(1.0, c_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin {
                            left: 13,
                            right: 10,
                            top: 6,
                            bottom: 6,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new("ORBS SPENT")
                                    .color(c_muted)
                                    .size(9.5)
                                    .strong(),
                            );
                            if spent.is_empty() || spent == "0 orbs" {
                                ui.label(RichText::new("0 orbs").color(c_muted).size(11.5));
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                                    for token in spent.split_whitespace() {
                                        let pretty = if let Some((k, v)) = token.split_once(':') {
                                            format!("{k} ×{v}")
                                        } else {
                                            token.to_string()
                                        };
                                        micro_pill(ui, &pretty, c_warn, true);
                                    }
                                });
                            }
                        });
                    paint_left_accent(ui, spent_resp.response.rect, c_warn);

                    ui.add_space(7.0);

                    // Live status + current rolled item card with left phase stripe
                    let item_resp = egui::Frame::NONE
                        .fill(c_card)
                        .stroke(Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(p_col.r(), p_col.g(), p_col.b(), 100),
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin {
                            left: 13,
                            right: 10,
                            top: 8,
                            bottom: 8,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.set_min_height((ui.available_height() - 4.0).max(76.0));
                            ui.horizontal(|ui| {
                                status_dot(
                                    ui,
                                    p_col,
                                    phase == GuiPhase::Running || phase == GuiPhase::Hit,
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&msg).color(p_col).size(12.5).strong(),
                                    )
                                    .truncate(),
                                );
                            });
                            if !item_name.is_empty() {
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&item_name).color(c_warn).size(12.0).strong(),
                                    )
                                    .truncate(),
                                );
                            }
                            ui.add_space(4.0);
                            let line_col = if phase == GuiPhase::Hit { c_sec } else { c_txt };
                            let dot_col = if phase == GuiPhase::Hit {
                                c_sec
                            } else {
                                c_muted
                            };
                            if mod_lines.is_empty() {
                                ui.label(
                                    RichText::new("Waiting for next item roll...")
                                        .color(c_muted)
                                        .size(11.5),
                                );
                            } else {
                                for ln in mod_lines.iter().take(5) {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        ui.label(RichText::new("•").color(dot_col).size(11.5));
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(ln).color(line_col).size(11.5),
                                            )
                                            .wrap(),
                                        );
                                    });
                                }
                            }
                        });
                    paint_left_accent(ui, item_resp.response.rect, p_col);
                });
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if phase == GuiPhase::Running {
            act_pause = true;
        } else {
            act_back = true;
        }
    }

    if act_pause {
        app.worker_stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if act_back {
        app.stop_worker();
        let mut st = app.state.lock().unwrap();
        st.craft_session_open = false;
        st.waiting_currency = None;
        if st.phase == GuiPhase::Running {
            st.phase = GuiPhase::Paused;
        } else if st.phase == GuiPhase::WaitingUser {
            st.phase = GuiPhase::Idle;
        }
    }
    if act_resume {
        app.start_rolling();
    }
    if act_hide {
        app.sync_window_visibility(ctx, false);
    }
    if act_quit {
        let _ = app.ev_tx.send(crate::gui::GuiEvent::Quit);
        ctx.request_repaint();
    }
}

fn stat_card(
    ui: &mut egui::Ui,
    title: &str,
    value: &str,
    val_col: Color32,
    progress: Option<(f32, Color32)>,
    t: crate::theme::HudTheme,
) {
    egui::Frame::NONE
        .fill(rgb_to_c32(t.surface_edit))
        .stroke(Stroke::new(1.0, rgb_to_c32(t.border)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(9, 6))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(title)
                    .color(rgb_to_c32(t.muted))
                    .size(9.5)
                    .strong(),
            );
            ui.add(
                egui::Label::new(RichText::new(value).color(val_col).size(12.5).strong())
                    .truncate(),
            );
            let bar_w = ui.available_width().max(1.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(bar_w, 3.0), egui::Sense::hover());
            if let Some((frac, bar_col)) = progress {
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(2), rgb_to_c32(t.extreme_bg));
                if frac > 0.0 {
                    let fill_rect = egui::Rect::from_min_size(
                        rect.min,
                        egui::vec2((rect.width() * frac).max(3.0), rect.height()),
                    );
                    ui.painter()
                        .rect_filled(fill_rect, CornerRadius::same(2), bar_col);
                }
            }
        });
}

// =========================================================================
// Centralized Calibration View (one place for all orb & item coordinates)
// =========================================================================

pub fn draw_calibrate_view(app: &mut PoeCraftApp, ctx: &egui::Context) {
    let t = app.theme;
    let c_bg = rgb_to_c32(t.bg);
    let c_hdr = rgb_to_c32(t.header_bg);
    let c_card = rgb_to_c32(t.surface_edit);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);

    let (phase, status_msg, coords, needed_slots) = {
        let st = app.state.lock().unwrap();
        let needed: Vec<String> = if st.active_tab() == "recipes" {
            st.active_recipe()
                .map(|r| r.orbs.clone())
                .unwrap_or_default()
        } else {
            required_orb_slots(st.cfg.currency)
                .into_iter()
                .map(String::from)
                .collect()
        };
        (st.phase, st.status_msg.clone(), st.coords.clone(), needed)
    };

    let has_missing = coords.as_ref().is_none_or(|c| {
        !c.missing_slots(needed_slots.iter().map(String::as_str))
            .is_empty()
    });
    let cap_key = app.opts.capture_key.to_ascii_uppercase();
    let mut do_back = false;
    let mut do_cancel_cal = false;
    let mut do_cal_missing = false;
    let mut do_cal_all_active = false;
    let mut do_cal_single: Option<(Vec<String>, bool)> = None;
    let mut do_point_both = false;
    let mut do_point_donor = false;
    let mut do_cal_tab: Option<(String, Option<String>)> = None;
    let mut do_cal_currency_subtabs = false;
    let mut do_del_tab: Option<String> = None;
    let mut do_cycle_orb_tab: Option<String> = None;
    let mut do_reload_coords = false;
    let (profile_name, coords_path) = {
        let st = app.state.lock().unwrap();
        (st.profile_name.clone(), st.coords_path.display().to_string())
    };

    egui::TopBottomPanel::top("cal_top")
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
                            RichText::new("Calibrate Coordinates")
                                .color(c_txt)
                                .size(13.0)
                                .strong(),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    let gap_w = ui.available_width().max(8.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(gap_w, 22.0));
                    let gap_drag = ui.interact(rect, ui.id().with("cal_drag"), egui::Sense::drag());
                    if gap_drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                },
                |ui| {
                    if phase == GuiPhase::Cal {
                        if primary_button(ui, "Stop Capture", c_err).clicked() {
                            do_cancel_cal = true;
                        }
                    } else if badge_button(ui, "Done / Back", c_pri, true).clicked() {
                        do_back = true;
                    }
                },
            );
        });

    egui::TopBottomPanel::bottom("cal_bottom")
        .resizable(false)
        .exact_height(26.0)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 4)),
        )
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!(
                    "Click any orb, item, bench point or Harvest station to capture it with {cap_key} · Esc to go back"
                ))
                .color(c_muted)
                .size(10.5),
            );
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(12, 10)),
        )
        .show(ctx, |ui| {
            // Live capture instruction banner or quick actions
            let banner_accent = if phase == GuiPhase::Cal {
                c_ter
            } else if coords.is_some() {
                c_pri
            } else {
                c_warn
            };
            let banner_col = if phase == GuiPhase::Cal {
                c_ter
            } else {
                c_border
            };
            let banner_resp = egui::Frame::NONE
                .fill(c_card)
                .stroke(Stroke::new(1.0, banner_col))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin {
                    left: 13,
                    right: 10,
                    top: 7,
                    bottom: 7,
                })
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if phase == GuiPhase::Cal {
                        ui.label(RichText::new(&status_msg).color(c_ter).size(13.0).strong());
                    } else {
                        split_row(
                            ui,
                            24.0,
                            250.0,
                            |ui| {
                                ui.label(RichText::new(format!("Profile: {}", profile_name)).color(c_muted).size(10.0));
                                if neutral_button(ui, "Reload", c_muted)
                                    .on_hover_text(format!("Reload coords/profile from {}", coords_path))
                                    .clicked()
                                {
                                    do_reload_coords = true;
                                }
                                let item_lbl = match coords {
                                    Some(ref c) => {
                                        format!("Target: {},{}", c.item_pos.x, c.item_pos.y)
                                    }
                                    None => "Target: --".into(),
                                };
                                ui.label(
                                    RichText::new(item_lbl)
                                        .color(if coords.is_some() { c_pri } else { c_warn })
                                        .size(12.0)
                                        .strong(),
                                );
                                if neutral_button(ui, "Set Target", c_txt).clicked() {
                                    do_cal_single = Some((Vec::new(), true));
                                }
                                let donor_lbl = match coords.as_ref().and_then(|c| c.donor_item_pos)
                                {
                                    Some(p) => format!("Donor: {},{}", p.x, p.y),
                                    None => "Donor: --".into(),
                                };
                                if neutral_button(ui, &donor_lbl, c_ter)
                                    .on_hover_text(
                                        "Capture Donor item inventory position (for Awakener's Orb merges)",
                                    )
                                    .clicked()
                                {
                                    do_point_donor = true;
                                }
                                if neutral_button(ui, "Both", c_muted)
                                    .on_hover_text("Capture Target + Donor inventory positions")
                                    .clicked()
                                {
                                    do_point_both = true;
                                }
                            },
                            |ui| {
                                if neutral_button(ui, "Recalibrate Active", c_muted)
                                    .on_hover_text(
                                        "Recapture all orbs for current tab/craft plan + Item",
                                    )
                                    .clicked()
                                {
                                    do_cal_all_active = true;
                                }
                                let cal_resp = if has_missing {
                                    primary_button(ui, "Calibrate Missing", c_pri)
                                } else {
                                    neutral_button(ui, "Calibrate Missing", c_txt)
                                };
                                if cal_resp
                                    .on_hover_text(
                                        "Capture only missing orbs for current tab/craft plan",
                                    )
                                    .clicked()
                                {
                                    do_cal_missing = true;
                                }
                            },
                        );
                    }
                });
            paint_left_accent(ui, banner_resp.response.rect, banner_accent);

            ui.add_space(8.0);

            egui::ScrollArea::vertical()
                .id_salt("cal_slots_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Optional Stash Tabs calibration section
                    split_row(
                        ui,
                        22.0,
                        235.0,
                        |ui| {
                            ui.label(
                                RichText::new("STASH TABS (OPTIONAL — AUTO-SWITCHED + VERIFIED)")
                                    .color(c_muted)
                                    .size(10.0)
                                    .strong(),
                            );
                        },
                        |ui| {
                            if badge_button(ui, "Calibrate General/Atlas/League", c_ter, true)
                                .on_hover_text(format!(
                                    "4-press {cap_key} capture: Currency -> General -> Atlas -> League"
                                ))
                                .clicked()
                            {
                                do_cal_currency_subtabs = true;
                            }
                        },
                    );
                    ui.add_space(3.0);

                    let mut tab_ids: Vec<(String, Option<String>)> = DEFAULT_STASH_TABS
                        .iter()
                        .map(|&(id, _, parent)| (id.to_string(), parent.map(String::from)))
                        .collect();
                    if let Some(ref c) = coords {
                        for (tid, entry) in &c.stash_tabs {
                            if !tab_ids.iter().any(|(id, _)| id == tid) {
                                tab_ids.push((tid.clone(), entry.parent_tab.clone()));
                            }
                        }
                    }

                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                        for (tid, parent) in &tab_ids {
                            let entry = coords.as_ref().and_then(|c| c.stash_tabs.get(tid));
                            let name = stash_tab_display_name(tid);
                            let lbl = match entry {
                                Some(e) => format!("{name}: {},{}", e.pos.x, e.pos.y),
                                None => format!("{name}: --"),
                            };
                            if badge_button(
                                ui,
                                &lbl,
                                if entry.is_some() { c_ter } else { c_muted },
                                entry.is_some(),
                            )
                            .on_hover_text(format!("Click to capture {name} tab position with {cap_key}"))
                            .clicked()
                            {
                                do_cal_tab = Some((tid.clone(), parent.clone()));
                            }
                            if entry.is_some()
                                && neutral_button(ui, "×", c_err)
                                    .on_hover_text(format!("Clear {name} tab"))
                                    .clicked()
                            {
                                do_del_tab = Some(tid.clone());
                            }
                        }
                    });

                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        let mut st = app.state.lock().unwrap();
                        ui.add_sized(
                            [145.0, 20.0],
                            egui::TextEdit::singleline(&mut st.custom_tab_buf)
                                .hint_text("Custom tab name..."),
                        );
                        let add_name = st.custom_tab_buf.trim().to_string();
                        if !add_name.is_empty() && neutral_button(ui, "+ Capture Tab", c_pri).clicked()
                        {
                            let slug: String = add_name
                                .chars()
                                .map(|ch| {
                                    if ch.is_ascii_alphanumeric() {
                                        ch.to_ascii_lowercase()
                                    } else {
                                        '_'
                                    }
                                })
                                .collect();
                            let slug = slug.trim_matches('_').to_string();
                            if !slug.is_empty() {
                                do_cal_tab = Some((slug, None));
                                st.custom_tab_buf.clear();
                            }
                        }
                    });

                    ui.add_space(8.0);

                    let has_tabs = coords.as_ref().is_some_and(|c| !c.stash_tabs.is_empty());

                    // Standard Currency Grid
                    ui.label(
                        RichText::new(if has_tabs {
                            "STANDARD CURRENCY (CLICK ORB TO CAPTURE · CLICK [TAB] TO ASSIGN STASH TAB)"
                        } else {
                            "STANDARD CURRENCY SLOTS (CLICK TO CAPTURE)"
                        })
                        .color(c_muted)
                        .size(10.0)
                        .strong(),
                    );
                    ui.add_space(4.0);

                    let cols = 3usize;
                    for chunk in STANDARD_CAL_SLOTS.chunks(cols) {
                        ui.columns(cols, |uis| {
                            for (i, &slot) in chunk.iter().enumerate() {
                                draw_orb_cal_cell(
                                    &mut uis[i],
                                    slot,
                                    coords.as_ref(),
                                    &needed_slots,
                                    has_tabs,
                                    &cap_key,
                                    c_pri,
                                    c_ter,
                                    c_warn,
                                    c_muted,
                                    c_txt,
                                    &mut do_cal_single,
                                    &mut do_cycle_orb_tab,
                                );
                            }
                        });
                        ui.add_space(3.0);
                    }

                    ui.add_space(8.0);

                    // Endgame / Influence / Merge Orbs Grid
                    ui.label(
                        RichText::new("INFLUENCE, MERGE & ENDGAME ORBS (CLICK TO CAPTURE)")
                            .color(c_muted)
                            .size(10.0)
                            .strong(),
                    );
                    ui.add_space(4.0);

                    for chunk in ENDGAME_CAL_SLOTS.chunks(cols) {
                        ui.columns(cols, |uis| {
                            for (i, &slot) in chunk.iter().enumerate() {
                                draw_orb_cal_cell(
                                    &mut uis[i],
                                    slot,
                                    coords.as_ref(),
                                    &needed_slots,
                                    has_tabs,
                                    &cap_key,
                                    c_pri,
                                    c_ter,
                                    c_warn,
                                    c_muted,
                                    c_txt,
                                    &mut do_cal_single,
                                    &mut do_cycle_orb_tab,
                                );
                            }
                        });
                        ui.add_space(3.0);
                    }
                });
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if phase == GuiPhase::Cal {
            do_cancel_cal = true;
        } else {
            do_back = true;
        }
    }

    if do_cancel_cal {
        app.stop_worker();
        app.set_hotkeys("idle");
        let mut st = app.state.lock().unwrap();
        st.phase = GuiPhase::Idle;
        st.status_msg = "Calibration stopped".into();
        st.status_tone = UiTone::Warning;
    }
    if do_back {
        app.state.lock().unwrap().show_calibrate = false;
    }
    if do_reload_coords {
        app.reload_coords_profile();
    }
    if do_cal_missing {
        app.start_calibrate(false);
    }
    if do_cal_all_active {
        app.start_calibrate(true);
    }
    if let Some((slots, inc_item)) = do_cal_single {
        app.start_calibrate_slots(slots, inc_item);
    }
    if do_point_both {
        app.start_capture_inventory_items(true);
    } else if do_point_donor {
        app.start_capture_donor_only();
    }
    if do_cal_currency_subtabs {
        app.start_calibrate_currency_subtabs();
    }
    if let Some((tab_id, parent)) = do_cal_tab {
        let p = parent.or_else(|| default_parent_for_stash_tab(&tab_id).map(String::from));
        app.start_calibrate_stash_tab(tab_id, p);
    }
    if let Some(tab_id) = do_del_tab {
        let mut st = app.state.lock().unwrap();
        if let Some(cur) = st.coords.clone() {
            let updated = cur.without_stash_tab(&tab_id);
            let pname = st.profile_name.clone();
            let cpath = st.coords_path.clone();
            if save_profile(&updated, &pname, &cpath).is_ok() {
                st.coords = Some(updated);
                st.status_msg = format!("Removed stash tab '{tab_id}'");
                st.status_tone = UiTone::Muted;
            }
        }
    }
    if let Some(orb_slot) = do_cycle_orb_tab {
        let mut st = app.state.lock().unwrap();
        if let Some(cur) = st.coords.clone()
            && !cur.stash_tabs.is_empty()
        {
            let mut choices: Vec<Option<String>> = vec![None];
            for tid in cur.stash_tabs.keys() {
                choices.push(Some(tid.clone()));
            }
            choices.push(Some("none".into()));
            let current = cur.orb_tabs.get(&orb_slot).cloned();
            let idx = choices.iter().position(|c| *c == current).unwrap_or(0);
            let next = choices[(idx + 1) % choices.len()].clone();
            let updated = cur.with_orb_tab(orb_slot, next);
            let pname = st.profile_name.clone();
            let cpath = st.coords_path.clone();
            if save_profile(&updated, &pname, &cpath).is_ok() {
                st.coords = Some(updated);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_orb_cal_cell(
    ui: &mut egui::Ui,
    slot: &str,
    coords: Option<&crate::config::CoordProfile>,
    needed_slots: &[String],
    has_tabs: bool,
    cap_key: &str,
    c_pri: Color32,
    c_ter: Color32,
    c_warn: Color32,
    c_muted: Color32,
    c_txt: Color32,
    do_cal_single: &mut Option<(Vec<String>, bool)>,
    do_cycle_orb_tab: &mut Option<String>,
) {
    let pt = coords.and_then(|c| c.get_slot(slot));
    let is_needed = needed_slots.iter().any(|s| s == slot);
    let short = orb_short_name(slot);
    let lbl = match pt {
        Some(p) => format!("{short}: {},{}", p.x, p.y),
        None if is_needed => format!("{short}: MISSING"),
        None => format!("{short}: --"),
    };
    let col = match pt {
        Some(_) if is_needed => c_pri,
        Some(_) => c_txt,
        None if is_needed => c_warn,
        None => c_muted,
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        if badge_button(ui, &lbl, col, is_needed)
            .on_hover_text(format!("Capture {short} position with {cap_key}"))
            .clicked()
        {
            *do_cal_single = Some((vec![slot.to_string()], false));
        }
        if has_tabs && pt.is_some() {
            let explicit = coords.and_then(|c| c.orb_tabs.get(slot).map(String::as_str));
            let resolved = coords.and_then(|c| c.resolve_tab_for_orb(slot));
            let (tab_lbl, tab_col) = match explicit {
                Some("none") => ("Inv".to_string(), c_muted),
                Some(tid) => (stash_tab_display_name(tid).chars().take(6).collect(), c_ter),
                None => match resolved {
                    Some(tid) => (
                        format!(
                            "~{}",
                            stash_tab_display_name(tid)
                                .chars()
                                .take(5)
                                .collect::<String>()
                        ),
                        c_muted,
                    ),
                    None => ("--".to_string(), c_muted),
                },
            };
            if neutral_button(ui, &tab_lbl, tab_col)
                .on_hover_text("Cycle assigned Stash Tab (Auto / Calibrated Tab / Inv)")
                .clicked()
            {
                *do_cycle_orb_tab = Some(slot.to_string());
            }
        }
    });
}

// =========================================================================
// Main Craft Selector View (Mods | Sockets | Recipes)
// =========================================================================

pub fn draw_main_view(app: &mut PoeCraftApp, ctx: &egui::Context) {
    let t = app.theme;
    let c_bg = rgb_to_c32(t.bg);
    let c_hdr = rgb_to_c32(t.header_bg);
    let c_well = rgb_to_c32(t.extreme_bg);
    let c_card = rgb_to_c32(t.surface_edit);
    let c_sel = rgb_to_c32(t.surface_hi);
    let c_hover = Color32::from_rgb(20, 23, 29);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);
    let err_hover_bg = Color32::from_rgba_unmultiplied(c_err.r(), c_err.g(), c_err.b(), 36);

    // Deferred actions so we never hold the Mutex across method calls
    let mut act_start = false;
    let mut act_pause = false;
    let mut act_open_cal = false;
    let mut act_test = false;
    let mut act_new_builder = false;
    let mut act_edit_builder: Option<usize> = None;
    let mut act_del_recipe: Option<usize> = None;
    let mut act_guide_step: Option<crate::guides::GuideStepAction> = None;
    let mut act_hide = false;
    let mut act_quit = false;

    let (cur_tab, phase, naming_preset, coords_ready) = {
        let st = app.state.lock().unwrap();
        let tab = st.active_tab().to_string();
        let ready = if tab == "recipes" {
            st.active_recipe().is_some_and(|rec| {
                st.coords.as_ref().is_some_and(|c| {
                    c.missing_slots(rec.orbs.iter().map(String::as_str))
                        .is_empty()
                })
            })
        } else if tab == "guides" {
            st.coords.is_some()
        } else {
            st.coords
                .as_ref()
                .is_some_and(|c| c.has_currency(st.cfg.currency))
        };
        (tab, st.phase, st.naming_preset, ready)
    };

    // ------------------------------------------------------------------
    // Fixed Top Panel: Titlebar (with Centralized Calibrate) + Target + Actions + Status
    // ------------------------------------------------------------------
    egui::TopBottomPanel::top("main_top_panel")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 8)),
        )
        .show(ctx, |ui| {
            // Row 0: Draggable Titlebar with Segmented Tabs (left) + Calibrate & Ghost Window Controls (right)
            split_row(
                ui,
                26.0,
                210.0,
                |ui| {
                    status_dot(ui, c_pri, true);
                    let drag_lbl = ui.add(
                        egui::Label::new(
                            RichText::new("PoE Craft").color(c_txt).size(13.0).strong(),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    if drag_lbl.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    ui.add_space(6.0);

                    // Segmented tab control inside a sunken OLED track
                    egui::Frame::NONE
                        .fill(c_well)
                        .stroke(Stroke::new(1.0, c_border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(2))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            for &tid in GUI_TABS {
                                let active = cur_tab == tid;
                                let mut btn = egui::Button::new(
                                    RichText::new(tab_label(tid))
                                        .color(if active { c_pri } else { c_muted })
                                        .size(11.5),
                                )
                                .min_size(egui::vec2(0.0, 20.0))
                                .corner_radius(CornerRadius::same(4));
                                if active {
                                    btn = btn.fill(c_sel).stroke(Stroke::new(
                                        1.0,
                                        Color32::from_rgba_unmultiplied(
                                            c_pri.r(),
                                            c_pri.g(),
                                            c_pri.b(),
                                            95,
                                        ),
                                    ));
                                } else {
                                    btn = btn.fill(Color32::TRANSPARENT).stroke(Stroke::NONE);
                                }
                                if ui.add(btn).clicked() {
                                    let mut st = app.state.lock().unwrap();
                                    st.cfg.active_tab = tid.to_string();
                                    if tid == "sockets" && !st.cfg.currency.is_socket() {
                                        st.cfg.currency = CurrencyKind::Chromatic;
                                        st.cfg.active_regex =
                                            default_target(CurrencyKind::Chromatic).into();
                                    }
                                    let _ = save_presets_config(&st.cfg, &st.presets_path);
                                }
                            }
                        });

                    // Draggable empty gap in middle of titlebar
                    let gap_w = ui.available_width().max(8.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(gap_w, 22.0));
                    let drag = ui.interact(rect, ui.id().with("tb_drag"), egui::Sense::drag());
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                },
                |ui| {
                    if ghost_button(ui, "×", c_muted, c_err, err_hover_bg)
                        .on_hover_text("Quit PoE Craft")
                        .clicked()
                    {
                        act_quit = true;
                    }
                    if ghost_button(ui, "–", c_muted, c_txt, c_sel)
                        .on_hover_text("Minimize to tray (Esc)")
                        .clicked()
                    {
                        act_hide = true;
                    }
                },
            );

            ui.add_space(6.0);

            // Global settings row (applies to every tab): max rolls, post-click delay,
            // insufficient-currency behavior, shift-click.
            if draw_global_settings_row(app, ui, coords_ready) {
                act_open_cal = true;
            }
            ui.add_space(5.0);

            if cur_tab == "guides" {
                crate::gui::guides_view::draw_guides_toolbar(app, ui);
                return;
            }

            // Row 1: Fixed-height Target / Recipe Description bar
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), ROW_H),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    if cur_tab == "recipes" {
                        let (rec_opt, mut r_target) = {
                            let st = app.state.lock().unwrap();
                            (st.active_recipe().cloned(), st.active_recipe_target())
                        };
                        if let Some(rec) = rec_opt {
                            if rec.uses_target() {
                                ui.label(RichText::new(">").color(c_pri).strong());
                                let w = ui.available_width().max(60.0);
                                let resp = ui.add_sized(
                                    [w, ROW_H],
                                    egui::TextEdit::singleline(&mut r_target)
                                        .hint_text("Craft Plan target..."),
                                );
                                if resp.changed() {
                                    app.state.lock().unwrap().set_active_recipe_target(r_target);
                                }
                            } else {
                                ui.label(RichText::new(">").color(c_pri).strong());
                                let desc = if let Some(ref bspec) = rec.builder_spec {
                                    bspec.preview_stop_text()
                                } else if rec.description.is_empty() {
                                    rec.name.clone()
                                } else {
                                    rec.description.clone()
                                };
                                ui.add(
                                    egui::Label::new(RichText::new(desc).color(c_muted).size(12.0))
                                        .truncate(),
                                );
                            }
                        } else {
                            ui.label(
                                RichText::new(
                                    "No craft plan selected — click '+ New' to build one",
                                )
                                .color(c_muted)
                                .size(12.0),
                            );
                        }
                    } else {
                        let mut st = app.state.lock().unwrap();
                        if st.naming_preset {
                            ui.label(RichText::new("Name >").color(c_pri).strong());
                            let w = (ui.available_width() - 118.0).max(60.0);
                            let resp = ui.add_sized(
                                [w, ROW_H],
                                egui::TextEdit::singleline(&mut st.preset_name_buf)
                                    .hint_text("Preset name..."),
                            );
                            let commit = primary_button(ui, "Save", c_pri).clicked()
                                || (resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                            if commit {
                                let pname = if st.preset_name_buf.trim().is_empty() {
                                    st.cfg.active_regex.clone()
                                } else {
                                    st.preset_name_buf.trim().to_string()
                                };
                                let p = Preset {
                                    name: pname,
                                    regex: st.cfg.active_regex.clone(),
                                    mode: st.cfg.mode,
                                    currency: st.cfg.currency,
                                };
                                st.cfg.presets.push(p);
                                let _ = save_presets_config(&st.cfg, &st.presets_path);
                                st.naming_preset = false;
                                st.preset_name_buf.clear();
                            }
                            if neutral_button(ui, "Cancel", c_muted).clicked() {
                                st.naming_preset = false;
                            }
                        } else {
                            ui.label(RichText::new(">").color(c_pri).strong());
                            let w = (ui.available_width() - 64.0).max(60.0);
                            let resp = ui.add_sized(
                                [w, ROW_H],
                                egui::TextEdit::singleline(&mut st.cfg.active_regex)
                                    .hint_text("Target regex or socket spec..."),
                            );
                            if resp.changed() {
                                let _ = save_presets_config(&st.cfg, &st.presets_path);
                            }
                            if neutral_button(ui, "+ Save", c_txt).clicked() {
                                st.naming_preset = true;
                                st.preset_name_buf.clear();
                            }
                        }
                    }
                },
            );

            ui.add_space(5.0);

            // Row 2: Action & Config Toolbar (responsive wrap so '+ New' and controls never clip)
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                if phase == GuiPhase::Running {
                    if primary_button(ui, "Pause (F7)", c_warn).clicked() {
                        act_pause = true;
                    }
                } else if primary_button(ui, "Start (F7)", c_pri).clicked() {
                    act_start = true;
                }

                if badge_button(
                    ui,
                    "Test",
                    if phase == GuiPhase::Test {
                        c_ter
                    } else {
                        c_txt
                    },
                    phase == GuiPhase::Test,
                )
                .clicked()
                {
                    act_test = true;
                }

                let mut st = app.state.lock().unwrap();
                if cur_tab == "recipes" {
                    if badge_button(ui, "+ New", c_pri, true)
                        .on_hover_text("Open PoEDB Visual Craft Plan Builder")
                        .clicked()
                    {
                        act_new_builder = true;
                    }
                    if !st.recipes.is_empty()
                        && neutral_button(ui, "Edit", c_txt)
                            .on_hover_text("Edit selected craft plan in Visual Builder")
                            .clicked()
                    {
                        let idx = st
                            .recipes
                            .iter()
                            .position(|r| r.id == st.cfg.active_recipe_id)
                            .unwrap_or(0);
                        act_edit_builder = Some(idx);
                    }
                    if neutral_button(ui, "Reload", c_muted)
                        .on_hover_text("Reload recipes.json")
                        .clicked()
                    {
                        let (recs, _) = load_recipes(&st.recipes_path, true, false);
                        st.recipes = recs;
                        st.status_msg = format!("Reloaded {} craft plans", st.recipes.len());
                        st.status_tone = UiTone::Secondary;
                    }
                    if st
                        .coords
                        .as_ref()
                        .is_some_and(|c| c.donor_item_pos.is_some())
                    {
                        let is_donor = st.recipe_target_slot == ItemSlot::Donor;
                        if badge_button(
                            ui,
                            if is_donor { "Donor" } else { "Target" },
                            if is_donor { c_ter } else { c_pri },
                            is_donor,
                        )
                        .on_hover_text(
                            "Toggle which inventory item RecipeEngine rolls (Target or Donor)",
                        )
                        .clicked()
                        {
                            st.recipe_target_slot = if is_donor {
                                ItemSlot::Target
                            } else {
                                ItemSlot::Donor
                            };
                        }
                    }
                } else if cur_tab == "sockets" {
                    let c_lbl = st.cfg.currency.tab_label();
                    if badge_button(ui, c_lbl, c_pri, true).clicked() {
                        let grp = CurrencyKind::SOCKET_GROUP;
                        let i = grp.iter().position(|&c| c == st.cfg.currency).unwrap_or(0);
                        st.cfg.currency = grp[(i + 1) % grp.len()];
                        st.cfg.active_regex = default_target(st.cfg.currency).into();
                        let _ = save_presets_config(&st.cfg, &st.presets_path);
                    }
                }
            });

            ui.add_space(6.0);

            // Row 3: Fixed 2-line Status Card
            let (accent, left_line, coords_txt, sub_line, sub_col) = {
                let st = app.state.lock().unwrap();
                let acc = match st.phase {
                    GuiPhase::Idle => tone_color(&t, st.status_tone),
                    p => phase_color(p, t),
                };
                let coords = if cur_tab == "recipes" {
                    match st.active_recipe() {
                        None => "no craft plan".into(),
                        Some(rec) => match st.coords {
                            Some(ref c) => c.format_for_orbs(&rec.orbs),
                            None => format!("uncalibrated ({} orbs)", rec.orbs.len()),
                        },
                    }
                } else if let Some(ref c) = st.coords {
                    c.format_for_currency(st.cfg.currency)
                } else {
                    format!("uncalibrated ({})", st.cfg.currency.short_tag())
                };
                let left = st.status_msg.clone();
                let (sub, scol) = if !st.mod_lines.is_empty() {
                    (
                        st.mod_lines.join("  |  "),
                        if st.phase == GuiPhase::Hit {
                            c_sec
                        } else {
                            c_txt
                        },
                    )
                } else {
                    (
                        "Ready — click Start or press F7 inside Path of Exile".into(),
                        c_muted,
                    )
                };
                (acc, left, coords, sub, scol)
            };

            let status_stroke = if phase == GuiPhase::Idle {
                c_border
            } else {
                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110)
            };

            let status_resp = egui::Frame::NONE
                .fill(c_card)
                .stroke(Stroke::new(1.0, status_stroke))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin {
                    left: 11,
                    right: 8,
                    top: 5,
                    bottom: 5,
                })
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    split_row(
                        ui,
                        18.0,
                        215.0,
                        |ui| {
                            status_dot(ui, accent, phase.is_active() || phase == GuiPhase::Hit);
                            ui.add(
                                egui::Label::new(RichText::new(left_line).color(accent).size(12.0))
                                    .truncate(),
                            );
                        },
                        |ui| {
                            ui.label(RichText::new(coords_txt).color(c_muted).size(11.0));
                        },
                    );
                    ui.add(
                        egui::Label::new(RichText::new(sub_line).color(sub_col).size(11.0))
                            .truncate(),
                    );
                });
            if phase != GuiPhase::Idle {
                paint_left_accent(ui, status_resp.response.rect, accent);
            }
        });

    // ------------------------------------------------------------------
    // Fixed Bottom Footer Panel
    // ------------------------------------------------------------------
    egui::TopBottomPanel::bottom("main_bottom_panel")
        .resizable(false)
        .exact_height(24.0)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 4)),
        )
        .show(ctx, |ui| {
            let footer_txt = if cur_tab == "guides" {
                "Click a guide for steps · check off progress · click → Builder to auto-roll · Esc back/tray".into()
            } else {
                format!(
                    "{} start/pause · {} test/capture · Esc tray · drag titlebar to move",
                    app.opts.toggle_key.to_ascii_uppercase(),
                    app.opts.capture_key.to_ascii_uppercase()
                )
            };
            ui.label(RichText::new(footer_txt).color(c_muted).size(10.5));
        });

    // ------------------------------------------------------------------
    // Central Panel: Scrollable Guides, Recipes, or Presets List
    // ------------------------------------------------------------------
    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(10, 6)),
        )
        .show(ctx, |ui| {
            if cur_tab == "guides" {
                let g_act = crate::gui::guides_view::draw_guides_body(app, ui);
                act_guide_step = g_act.step_action;
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt("main_list_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if cur_tab == "recipes" {
                        let (recipes_snap, active_id) = {
                            let st = app.state.lock().unwrap();
                            (
                                st.recipes.clone(),
                                st.active_recipe().map(|r| r.id.clone()).unwrap_or_default(),
                            )
                        };
                        if recipes_snap.is_empty() {
                            ui.add_space(28.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("No custom craft plans yet")
                                        .color(c_muted)
                                        .size(13.0)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                if primary_button(ui, "+ Create Your First Craft Plan", c_pri)
                                    .clicked()
                                {
                                    act_new_builder = true;
                                }
                            });
                        }
                        for (ridx, rec) in recipes_snap.iter().enumerate() {
                            let is_active = rec.id == active_id;
                            let orbs = rec
                                .orbs
                                .iter()
                                .map(|o| orb_short_name(o).to_ascii_lowercase())
                                .collect::<Vec<_>>()
                                .join(" · ");

                            let row_id = ui.make_persistent_id(("rec_row", &rec.id));
                            let was_hovered = ui
                                .ctx()
                                .data(|d| d.get_temp::<bool>(row_id))
                                .unwrap_or(false);
                            let (row_bg, row_stroke) = if is_active {
                                (
                                    c_sel,
                                    Stroke::new(
                                        1.0,
                                        Color32::from_rgba_unmultiplied(
                                            c_pri.r(),
                                            c_pri.g(),
                                            c_pri.b(),
                                            65,
                                        ),
                                    ),
                                )
                            } else if was_hovered {
                                (c_hover, Stroke::new(1.0, c_border))
                            } else {
                                (Color32::TRANSPARENT, Stroke::new(1.0, Color32::TRANSPARENT))
                            };
                            let frame_resp = egui::Frame::NONE
                                .fill(row_bg)
                                .stroke(row_stroke)
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin {
                                    left: 9,
                                    right: 6,
                                    top: 3,
                                    bottom: 3,
                                })
                                .show(ui, |ui| {
                                    split_row(
                                        ui,
                                        24.0,
                                        225.0,
                                        |ui| {
                                            let lbl = if is_active {
                                                RichText::new(&rec.name)
                                                    .color(c_txt)
                                                    .size(12.5)
                                                    .strong()
                                            } else {
                                                RichText::new(&rec.name).color(c_txt).size(12.5)
                                            };
                                            let btn = ui.add(
                                                egui::Button::new(lbl)
                                                    .fill(Color32::TRANSPARENT)
                                                    .stroke(Stroke::NONE)
                                                    .truncate(),
                                            );
                                            if btn.clicked() {
                                                let mut st = app.state.lock().unwrap();
                                                st.cfg.active_recipe_id = rec.id.clone();
                                                let _ =
                                                    save_presets_config(&st.cfg, &st.presets_path);
                                            }
                                        },
                                        |ui| {
                                            if ghost_button(ui, "×", c_muted, c_err, err_hover_bg)
                                                .on_hover_text("Delete craft plan")
                                                .clicked()
                                            {
                                                act_del_recipe = Some(ridx);
                                            }
                                            if neutral_button(ui, "Edit", c_txt)
                                                .on_hover_text("Edit in Visual Craft Plan Builder")
                                                .clicked()
                                            {
                                                act_edit_builder = Some(ridx);
                                            }
                                            ui.label(RichText::new(orbs).color(c_muted).size(11.0));
                                        },
                                    );
                                });
                            let r = frame_resp.response.rect;
                            let hovered = ui.rect_contains_pointer(r);
                            ui.ctx().data_mut(|d| d.insert_temp(row_id, hovered));
                            if is_active {
                                paint_left_accent(ui, r, c_pri);
                            }
                            ui.add_space(2.0);
                        }
                    } else {
                        let mut del_preset: Option<usize> = None;
                        let mut pick_preset: Option<usize> = None;
                        {
                            let st = app.state.lock().unwrap();
                            let want_sock = cur_tab == "sockets";
                            for (idx, p) in st.cfg.presets.iter().enumerate() {
                                if p.currency.is_socket() != want_sock {
                                    continue;
                                }
                                let is_active =
                                    p.regex == st.cfg.active_regex && p.currency == st.cfg.currency;
                                let row_id = ui.make_persistent_id(("pre_row", idx));
                                let was_hovered = ui
                                    .ctx()
                                    .data(|d| d.get_temp::<bool>(row_id))
                                    .unwrap_or(false);
                                let (row_bg, row_stroke) = if is_active {
                                    (
                                        c_sel,
                                        Stroke::new(
                                            1.0,
                                            Color32::from_rgba_unmultiplied(
                                                c_pri.r(),
                                                c_pri.g(),
                                                c_pri.b(),
                                                65,
                                            ),
                                        ),
                                    )
                                } else if was_hovered {
                                    (c_hover, Stroke::new(1.0, c_border))
                                } else {
                                    (Color32::TRANSPARENT, Stroke::new(1.0, Color32::TRANSPARENT))
                                };
                                let frame_resp = egui::Frame::NONE
                                    .fill(row_bg)
                                    .stroke(row_stroke)
                                    .corner_radius(CornerRadius::same(5))
                                    .inner_margin(Margin {
                                        left: 9,
                                        right: 6,
                                        top: 3,
                                        bottom: 3,
                                    })
                                    .show(ui, |ui| {
                                        split_row(
                                            ui,
                                            24.0,
                                            220.0,
                                            |ui| {
                                                let text = format!(
                                                    "{} [{}]",
                                                    p.name,
                                                    p.currency.short_tag()
                                                );
                                                let lbl = if is_active {
                                                    RichText::new(text)
                                                        .color(c_txt)
                                                        .size(12.5)
                                                        .strong()
                                                } else {
                                                    RichText::new(text).color(c_txt).size(12.5)
                                                };
                                                let btn = ui.add(
                                                    egui::Button::new(lbl)
                                                        .fill(Color32::TRANSPARENT)
                                                        .stroke(Stroke::NONE)
                                                        .truncate(),
                                                );
                                                if btn.clicked() {
                                                    pick_preset = Some(idx);
                                                }
                                            },
                                            |ui| {
                                                if ghost_button(
                                                    ui,
                                                    "×",
                                                    c_muted,
                                                    c_err,
                                                    err_hover_bg,
                                                )
                                                .clicked()
                                                {
                                                    del_preset = Some(idx);
                                                }
                                                let short_rx = if p.regex.len() > 28 {
                                                    format!("{}...", &p.regex[..25])
                                                } else {
                                                    p.regex.clone()
                                                };
                                                ui.label(
                                                    RichText::new(short_rx)
                                                        .color(c_muted)
                                                        .size(11.0),
                                                );
                                            },
                                        );
                                    });
                                let r = frame_resp.response.rect;
                                let hovered = ui.rect_contains_pointer(r);
                                ui.ctx().data_mut(|d| d.insert_temp(row_id, hovered));
                                if is_active {
                                    paint_left_accent(ui, r, c_pri);
                                }
                                ui.add_space(2.0);
                            }
                        }
                        if let Some(i) = pick_preset {
                            let mut st = app.state.lock().unwrap();
                            if let Some(p) = st.cfg.presets.get(i).cloned() {
                                st.cfg.active_regex = p.regex;
                                st.cfg.currency = p.currency;
                                st.cfg.mode = p.mode;
                                let _ = save_presets_config(&st.cfg, &st.presets_path);
                            }
                        }
                        if let Some(i) = del_preset {
                            let mut st = app.state.lock().unwrap();
                            if i < st.cfg.presets.len() {
                                st.cfg.presets.remove(i);
                                let _ = save_presets_config(&st.cfg, &st.presets_path);
                            }
                        }
                    }
                });
        });

    // Esc cancels editor/detail/preset naming, or minimizes cleanly to tray when idle
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if cur_tab == "guides" {
            let mut st = app.state.lock().unwrap();
            if st.guide_editor.is_some() {
                st.guide_editor = None;
            } else if st.active_guide_id.is_some() {
                st.active_guide_id = None;
            } else if !phase.is_active() {
                act_hide = true;
            }
        } else if naming_preset {
            app.state.lock().unwrap().naming_preset = false;
        } else if !phase.is_active() {
            act_hide = true;
        }
    }

    // Dispatch deferred actions
    if act_hide {
        app.sync_window_visibility(ctx, false);
    }
    if act_quit {
        let _ = app.ev_tx.send(crate::gui::GuiEvent::Quit);
        ctx.request_repaint();
    }
    if act_start {
        app.start_rolling();
    }
    if act_pause {
        app.worker_stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if act_open_cal {
        app.state.lock().unwrap().show_calibrate = true;
    }
    if act_test {
        app.start_test();
    }
    if act_new_builder {
        app.open_new_builder();
    }
    if let Some(idx) = act_edit_builder {
        app.open_edit_builder(idx);
    }
    if let Some(idx) = act_del_recipe {
        app.delete_recipe(idx);
    }
    if let Some(act) = act_guide_step {
        app.apply_guide_step_action(act);
    }
}

fn phase_color(phase: GuiPhase, t: crate::theme::HudTheme) -> Color32 {
    match phase {
        GuiPhase::Hit => rgb_to_c32(t.secondary),
        GuiPhase::Running | GuiPhase::Cal | GuiPhase::Test => rgb_to_c32(t.tertiary),
        GuiPhase::WaitingUser => rgb_to_c32(t.warning),
        GuiPhase::Error => rgb_to_c32(t.error),
        GuiPhase::Paused | GuiPhase::Limit => rgb_to_c32(t.warning),
        GuiPhase::Idle => rgb_to_c32(t.muted),
    }
}

/// Global (tab-independent) roll settings shown under the tab bar on every tab.
fn draw_global_settings_row(app: &mut PoeCraftApp, ui: &mut egui::Ui, coords_ready: bool) -> bool {
    let t = app.theme;
    let c_pri = rgb_to_c32(t.primary);
    let c_warn = rgb_to_c32(t.warning);
    let mut open_cal = false;
    let c_sec = rgb_to_c32(t.secondary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_muted = rgb_to_c32(t.muted);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
        let cal_lbl = if coords_ready {
            "Calibrate OK"
        } else {
            "Calibrate !"
        };
        if badge_button(
            ui,
            cal_lbl,
            if coords_ready { c_pri } else { c_warn },
            !coords_ready,
        )
        .on_hover_text("Open centralized orb & item coordinate calibration")
        .clicked()
        {
            open_cal = true;
        }
        let mut st = app.state.lock().unwrap();
        let r_lbl = format!("{}r", st.cfg.max_rolls);
        if neutral_button(ui, &r_lbl, c_muted)
            .on_hover_text("Max rolls / steps")
            .clicked()
        {
            let i = MAX_ROLLS_CHOICES
                .iter()
                .position(|&x| x == st.cfg.max_rolls)
                .unwrap_or(2);
            st.cfg.max_rolls = MAX_ROLLS_CHOICES[(i + 1) % MAX_ROLLS_CHOICES.len()];
            let _ = save_presets_config(&st.cfg, &st.presets_path);
        }

        let d_lbl = format!("{}ms", st.cfg.delay_ms);
        if neutral_button(ui, &d_lbl, c_muted)
            .on_hover_text("Post-click delay")
            .clicked()
        {
            let i = DELAY_CHOICES
                .iter()
                .position(|&x| x == st.cfg.delay_ms)
                .unwrap_or(1);
            st.cfg.delay_ms = DELAY_CHOICES[(i + 1) % DELAY_CHOICES.len()];
            let _ = save_presets_config(&st.cfg, &st.presets_path);
        }

        let w_lbl = if st.cfg.wait_on_insufficient_currency {
            "Wait"
        } else {
            "Stop"
        };
        if badge_button(
            ui,
            w_lbl,
            if st.cfg.wait_on_insufficient_currency {
                c_ter
            } else {
                c_muted
            },
            st.cfg.wait_on_insufficient_currency,
        )
        .on_hover_text(
            "Insufficient currency behavior: Wait pauses for restock + F7 resume; Stop aborts immediately",
        )
        .clicked()
        {
            st.cfg.wait_on_insufficient_currency =
                !st.cfg.wait_on_insufficient_currency;
            let _ = save_presets_config(&st.cfg, &st.presets_path);
        }

        let cf_lbl = if st.cfg.confirm_irreversible {
            "Confirm"
        } else {
            "Hands-off"
        };
        if badge_button(
            ui,
            cf_lbl,
            if st.cfg.confirm_irreversible {
                c_warn
            } else {
                c_muted
            },
            st.cfg.confirm_irreversible,
        )
        .on_hover_text(
            "Confirm before irreversible automated crafts (bench). Hands-off runs them without asking",
        )
        .clicked()
        {
            st.cfg.confirm_irreversible = !st.cfg.confirm_irreversible;
            let _ = save_presets_config(&st.cfg, &st.presets_path);
        }

        let s_lbl = if st.cfg.shift_click { "Shift" } else { "Click" };
        if badge_button(
            ui,
            s_lbl,
            if st.cfg.shift_click { c_sec } else { c_muted },
            st.cfg.shift_click,
        )
        .on_hover_text("Hold Shift for faster consecutive same-orb rolling")
        .clicked()
        {
            st.cfg.shift_click = !st.cfg.shift_click;
            let _ = save_presets_config(&st.cfg, &st.presets_path);
        }

        ui.label(RichText::new("League:").color(c_muted).size(11.0));
        let mut league_changed = false;
        let mut do_auto_sc = false;
        let mut do_refresh_leagues = false;
        egui::ComboBox::from_id_salt("trade_league_combo")
            .width(140.0)
            .selected_text(if st.cfg.trade_league.trim().is_empty() { "Standard" } else { st.cfg.trade_league.as_str() })
            .show_ui(ui, |ui| {
                let mut opts = st.trade_leagues.clone();
                if !opts.iter().any(|x| x.eq_ignore_ascii_case(&st.cfg.trade_league)) && !st.cfg.trade_league.trim().is_empty() {
                    opts.insert(0, st.cfg.trade_league.clone());
                }
                for league in opts {
                    if ui.selectable_label(st.cfg.trade_league.eq_ignore_ascii_case(&league), &league).clicked() {
                        st.cfg.trade_league = league;
                        league_changed = true;
                    }
                }
            });
        if badge_button(ui, "Auto SC", c_ter, false)
            .on_hover_text("Auto-detect current challenge Softcore league (from PoE trade leagues)")
            .clicked()
        {
            do_auto_sc = true;
        }
        if neutral_button(ui, "↻", c_muted)
            .on_hover_text("Refresh league list from PoE trade")
            .clicked()
        {
            do_refresh_leagues = true;
        }

        if do_refresh_leagues || do_auto_sc {
            let path = crate::trade::default_trade_leagues_file();
            match crate::trade::sync_trade_leagues_to_file(&path) {
                Ok(leagues) => {
                    let mut ids = crate::trade::league_ids_for_dropdown(&leagues);
                    if !ids.iter().any(|x| x.eq_ignore_ascii_case(&st.cfg.trade_league)) {
                        ids.insert(0, st.cfg.trade_league.clone());
                    }
                    st.trade_leagues = ids;
                    if do_auto_sc {
                        if let Some(sc) = crate::trade::pick_current_challenge_sc(&leagues) {
                            st.cfg.trade_league = sc.clone();
                            if !st.trade_leagues.iter().any(|x| x.eq_ignore_ascii_case(&sc)) {
                                st.trade_leagues.insert(0, sc.clone());
                            }
                            st.status_msg = format!("League set to current challenge SC: {sc}");
                            st.status_tone = UiTone::Secondary;
                            league_changed = true;
                        } else {
                            st.status_msg = "Could not detect current challenge SC league; pick manually".into();
                            st.status_tone = UiTone::Warning;
                        }
                    } else {
                        st.status_msg = format!("Refreshed {} trade leagues", st.trade_leagues.len());
                        st.status_tone = UiTone::Secondary;
                    }
                }
                Err(e) => {
                    st.status_msg = format!("League refresh failed: {e}");
                    st.status_tone = UiTone::Error;
                }
            }
        }

        if league_changed {
            if st.cfg.trade_league.trim().is_empty() {
                st.cfg.trade_league = "Standard".into();
            }
            let _ = save_presets_config(&st.cfg, &st.presets_path);
        }
    });
    open_cal
}
