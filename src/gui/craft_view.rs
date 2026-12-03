//! Main crafting view (Mods | Sockets | Recipes), Focused Active Craft view,
//! and Centralized Calibration panel for the native `egui` GUI.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, ViewportCommand};

use crate::config::{
    DELAY_CHOICES, MAX_ROLLS_CHOICES, Preset, VALID_TABS, default_target, orb_short_name,
    required_orb_slots, save_presets_config, tab_label,
};
use crate::gui::{
    GuiPhase, PoeCraftApp, UiTone, badge_button, danger_button, ghost_button, micro_pill,
    neutral_button, paint_left_accent, primary_button, rgb_to_c32, split_row, status_dot,
    status_pill, tone_color,
};
use crate::matcher::MatchMode;
use crate::parser::CurrencyKind;
use crate::recipe::load_recipes;

const ROW_H: f32 = 24.0;

const ALL_CAL_SLOTS: &[&str] = &[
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

    let (phase, title, goal, item_name, rolls, max_rolls, rate, elapsed_s, spent, msg, mod_lines) = {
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
    egui::TopBottomPanel::bottom("active_craft_bottom")
        .resizable(false)
        .exact_height(42.0)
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
                220.0,
                |ui| {
                    if phase == GuiPhase::Running {
                        if primary_button(ui, "Pause (F7)", c_warn).clicked() {
                            act_pause = true;
                        }
                        if danger_button(ui, "Stop & Back", c_err).clicked() {
                            act_pause = true;
                            act_back = true;
                        }
                    } else {
                        if primary_button(ui, "Resume (F7)", c_pri).clicked() {
                            act_resume = true;
                        }
                        if neutral_button(ui, "Back to Crafts", c_txt).clicked() {
                            act_back = true;
                        }
                    }
                },
                |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} pause/resume · Esc stop",
                            app.opts.toggle_key.to_ascii_uppercase()
                        ))
                        .color(c_muted)
                        .size(11.0),
                    );
                },
            );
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
        if st.phase == GuiPhase::Running {
            st.phase = GuiPhase::Paused;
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
                    "Click any orb or Item to capture its position in PoE using {cap_key} · Esc to go back"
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
                                let item_lbl = match coords {
                                    Some(ref c) => {
                                        format!("Item Pos: {}, {}", c.item_pos.x, c.item_pos.y)
                                    }
                                    None => "Item Pos: uncalibrated".into(),
                                };
                                ui.label(
                                    RichText::new(item_lbl)
                                        .color(if coords.is_some() { c_pri } else { c_warn })
                                        .size(12.5)
                                        .strong(),
                                );
                                if neutral_button(ui, "Set Item", c_txt).clicked() {
                                    do_cal_single = Some((Vec::new(), true));
                                }
                            },
                            |ui| {
                                if neutral_button(ui, "Recalibrate Active", c_muted)
                                    .on_hover_text(
                                        "Recapture all orbs for current tab/recipe + Item",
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
                                        "Capture only missing orbs for current tab/recipe",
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

            ui.add_space(10.0);

            // Grid of all orb slots
            ui.label(
                RichText::new("CURRENCY SLOTS (CLICK TO CAPTURE)")
                    .color(c_muted)
                    .size(10.5)
                    .strong(),
            );
            ui.add_space(4.0);

            egui::ScrollArea::vertical()
                .id_salt("cal_slots_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let cols = 3usize;
                    for chunk in ALL_CAL_SLOTS.chunks(cols) {
                        ui.columns(cols, |uis| {
                            for (i, &slot) in chunk.iter().enumerate() {
                                let pt = coords.as_ref().and_then(|c| c.get_slot(slot));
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
                                if badge_button(&mut uis[i], &lbl, col, is_needed)
                                    .on_hover_text(format!(
                                        "Capture {short} position with {cap_key}"
                                    ))
                                    .clicked()
                                {
                                    do_cal_single = Some((vec![slot.to_string()], false));
                                }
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
    if do_cal_missing {
        app.start_calibrate(false);
    }
    if do_cal_all_active {
        app.start_calibrate(true);
    }
    if let Some((slots, inc_item)) = do_cal_single {
        app.start_calibrate_slots(slots, inc_item);
    }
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
                            for &tid in VALID_TABS {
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
                                    if tid == "mods" && st.cfg.currency.is_socket() {
                                        st.cfg.currency = CurrencyKind::Alt;
                                        st.cfg.active_regex =
                                            default_target(CurrencyKind::Alt).into();
                                    } else if tid == "sockets" && !st.cfg.currency.is_socket() {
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
                        act_open_cal = true;
                    }
                },
            );

            ui.add_space(6.0);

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
                                        .hint_text("Recipe target..."),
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
                                RichText::new("No recipe selected — click '+ New' to build one")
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

            // Row 2: Action buttons (Start + Test; Calibrate is centralized in the top titlebar)
            split_row(
                ui,
                24.0,
                380.0,
                |ui| {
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
                },
                |ui| {
                    let mut st = app.state.lock().unwrap();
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

                    if cur_tab == "recipes" {
                        if neutral_button(ui, "Reload", c_muted)
                            .on_hover_text("Reload recipes.json")
                            .clicked()
                        {
                            let (recs, _) = load_recipes(&st.recipes_path, true, false);
                            st.recipes = recs;
                            st.status_msg = format!("Reloaded {} recipes", st.recipes.len());
                            st.status_tone = UiTone::Secondary;
                        }
                        if !st.recipes.is_empty()
                            && neutral_button(ui, "Edit", c_txt)
                                .on_hover_text("Edit selected recipe in Visual Builder")
                                .clicked()
                        {
                            let idx = st
                                .recipes
                                .iter()
                                .position(|r| r.id == st.cfg.active_recipe_id)
                                .unwrap_or(0);
                            act_edit_builder = Some(idx);
                        }
                        if badge_button(ui, "+ New", c_pri, true)
                            .on_hover_text("Open PoEDB Visual Recipe Builder")
                            .clicked()
                        {
                            act_new_builder = true;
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
                    } else {
                        let f_lbl = if st.cfg.include_fractured {
                            "frac"
                        } else {
                            "nofrac"
                        };
                        if badge_button(
                            ui,
                            f_lbl,
                            if st.cfg.include_fractured {
                                c_warn
                            } else {
                                c_muted
                            },
                            st.cfg.include_fractured,
                        )
                        .clicked()
                        {
                            st.cfg.include_fractured = !st.cfg.include_fractured;
                            let _ = save_presets_config(&st.cfg, &st.presets_path);
                        }

                        let m_lbl = st.cfg.mode.as_str();
                        if neutral_button(ui, m_lbl, c_txt).clicked() {
                            st.cfg.mode = match st.cfg.mode {
                                MatchMode::Mods => MatchMode::Full,
                                MatchMode::Full => MatchMode::Advanced,
                                MatchMode::Advanced => MatchMode::Mods,
                            };
                            let _ = save_presets_config(&st.cfg, &st.presets_path);
                        }

                        let c_lbl = st.cfg.currency.tab_label();
                        if badge_button(ui, c_lbl, c_pri, true).clicked() {
                            let grp = CurrencyKind::MOD_GROUP;
                            let i = grp.iter().position(|&c| c == st.cfg.currency).unwrap_or(0);
                            st.cfg.currency = grp[(i + 1) % grp.len()];
                            let _ = save_presets_config(&st.cfg, &st.presets_path);
                        }
                    }
                },
            );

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
                        None => "no recipe".into(),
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
            ui.label(
                RichText::new(format!(
                    "{} start/pause · {} test/capture · Esc tray · drag titlebar to move",
                    app.opts.toggle_key.to_ascii_uppercase(),
                    app.opts.capture_key.to_ascii_uppercase()
                ))
                .color(c_muted)
                .size(10.5),
            );
        });

    // ------------------------------------------------------------------
    // Central Panel: Scrollable Recipes or Presets List
    // ------------------------------------------------------------------
    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(10, 6)),
        )
        .show(ctx, |ui| {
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
                                    RichText::new("No custom recipes yet")
                                        .color(c_muted)
                                        .size(13.0)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                if primary_button(ui, "+ Create Your First Recipe", c_pri).clicked()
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
                                                .on_hover_text("Delete recipe")
                                                .clicked()
                                            {
                                                act_del_recipe = Some(ridx);
                                            }
                                            if neutral_button(ui, "Edit", c_txt)
                                                .on_hover_text("Edit in Visual Recipe Builder")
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

    // Esc cancels preset naming, or minimizes cleanly to tray when idle
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if naming_preset {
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
}

fn phase_color(phase: GuiPhase, t: crate::theme::HudTheme) -> Color32 {
    match phase {
        GuiPhase::Hit => rgb_to_c32(t.secondary),
        GuiPhase::Running | GuiPhase::Cal | GuiPhase::Test => rgb_to_c32(t.tertiary),
        GuiPhase::Error => rgb_to_c32(t.error),
        GuiPhase::Paused | GuiPhase::Limit => rgb_to_c32(t.warning),
        GuiPhase::Idle => rgb_to_c32(t.muted),
    }
}
