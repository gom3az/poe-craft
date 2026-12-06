//! Native `egui` PoEDB Visual Recipe Builder view (`880×560`) with fixed top/bottom
//! panels, 2-level item taxonomy dropdowns, 6 Influence pools, AND/OR Group A/B/C logic,
//! `#tag` + fuzzy search, `F9` live item scan, hover tier tables, and spawn-weight roll odds.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, ViewportCommand};

use crate::gui::{
    PoeCraftApp, badge_button, danger_button, micro_pill, neutral_button, paint_left_accent,
    primary_button, rgb_to_c32, split_row, status_dot,
};
use crate::mod_db::{INFLUENCE_KEYS, POEDB_GROUPS};
use crate::recipe_builder::{
    CraftOrb, ILVL_CHOICES, MOD_GROUPS, ModRole, clamp_tier_for_entry, format_tier,
    format_tier_for_entry, next_mod_group, next_tier_for_entry, short_mod_label,
};
use crate::trade;

pub fn draw_builder_view(app: &mut PoeCraftApp, ctx: &egui::Context) {
    let t = app.theme;
    let c_bg = rgb_to_c32(t.bg);
    let c_hdr = rgb_to_c32(t.header_bg);
    let c_card = rgb_to_c32(t.surface_edit);
    let c_sel = rgb_to_c32(t.surface_hi);
    let c_hover = Color32::from_rgb(20, 23, 29);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_elev = rgb_to_c32(t.elevated);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);
    let c_subtle = Color32::from_rgb(86, 96, 112);
    let c_tier_hi = Color32::from_rgb(184, 196, 212);
    let c_tag = Color32::from_rgba_unmultiplied(c_pri.r(), c_pri.g(), c_pri.b(), 165);

    let mut do_cancel = false;
    let mut do_save = false;
    let mut do_scan = false;
    let mut do_sync_db = false;

    let db = {
        let mut st = app.state.lock().unwrap();
        let db = st.ensure_mod_db();
        if let Some(ref mut b) = st.builder {
            b.ensure_search(&db);
        }
        db
    };

    // ------------------------------------------------------------------
    // Fixed Top Panel: Titlebar + Name/Method + Base/Influences + Goal + Chips + Search
    // ------------------------------------------------------------------
    egui::TopBottomPanel::top("builder_top_panel")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 8)),
        )
        .show(ctx, |ui| {
            // Row 0: Draggable Titlebar + Scan F9 + Sync DB + Save + Cancel
            split_row(
                ui,
                24.0,
                305.0,
                |ui| {
                    status_dot(ui, c_pri, true);
                    let drag = ui.add(
                        egui::Label::new(
                            RichText::new("Visual Craft Plan Builder")
                                .color(c_txt)
                                .size(13.0)
                                .strong(),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    ui.label(
                        RichText::new(format!("({} mods)", db.mods.len()))
                            .color(c_muted)
                            .size(11.5),
                    );
                    let gap_w = ui.available_width().max(8.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(gap_w, 22.0));
                    let gap_drag = ui.interact(rect, ui.id().with("b_drag"), egui::Sense::drag());
                    if gap_drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                },
                |ui| {
                    if danger_button(ui, "Cancel", c_err).clicked() {
                        do_cancel = true;
                    }
                    if primary_button(ui, "Save", c_pri).clicked() {
                        do_save = true;
                    }
                    let (scanning, syncing) = {
                        let st = app.state.lock().unwrap();
                        st.builder
                            .as_ref()
                            .map(|b| (b.scanning, b.syncing_db))
                            .unwrap_or((false, false))
                    };
                    if badge_button(
                        ui,
                        if syncing { "Syncing..." } else { "Sync DB" },
                        if syncing { c_ter } else { c_muted },
                        syncing,
                    )
                    .on_hover_text("Download latest RePoE GGPK mod database")
                    .clicked()
                    {
                        do_sync_db = true;
                    }
                    if badge_button(
                        ui,
                        if scanning { "Press F9 in PoE..." } else { "Scan F9" },
                        if scanning { c_warn } else { c_txt },
                        scanning,
                    )
                    .on_hover_text(
                        "Hover any item in PoE & press F9 to auto-detect base/ilvl/influences & capture mods",
                    )
                    .clicked()
                    {
                        do_scan = true;
                    }
                },
            );

            ui.add_space(5.0);

            let mut st = app.state.lock().unwrap();
            let mut custom_buf = std::mem::take(&mut st.custom_mod_buf);
            let trade_league_cfg = st.cfg.trade_league.clone();
            let Some(ref mut b) = st.builder else {
                st.custom_mod_buf = custom_buf;
                return;
            };

            // Row 1: Recipe Name + Composable Orb Checklist
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Name:").color(c_muted).size(12.0));
                let ph = b.spec.effective_name();
                ui.add_sized(
                    [210.0, 22.0],
                    egui::TextEdit::singleline(&mut b.spec.name).hint_text(ph),
                );
                ui.add_space(4.0);
                ui.label(RichText::new("Orbs:").color(c_muted).size(12.0));
                for &orb in CraftOrb::ALL {
                    let on = b.spec.has_orb(orb);
                    let lbl = if on {
                        format!("✓ {}", orb.short_label())
                    } else {
                        orb.short_label().to_string()
                    };
                    if badge_button(ui, &lbl, if on { c_pri } else { c_muted }, on)
                        .on_hover_text(orb.tooltip())
                        .clicked()
                    {
                        b.spec.toggle_orb(orb);
                    }
                }
            });

            ui.add_space(3.0);

            // Row 2: PoEDB Group + Base Sub-Type + ilvl + 6 Influences
            ui.horizontal(|ui| {
                ui.label(RichText::new("Base:").color(c_muted).size(12.0));
                egui::ComboBox::from_id_salt("poedb_group")
                    .width(96.0)
                    .selected_text(&b.spec.group)
                    .show_ui(ui, |ui| {
                        for &g in POEDB_GROUPS {
                            if ui.selectable_label(b.spec.group == g, g).clicked() {
                                b.spec.group = g.to_string();
                                b.spec.base_name = None;
                                if g == "All" {
                                    b.spec.profile_id = None;
                                } else {
                                    b.spec.profile_id =
                                        db.profiles_in_group(g).first().map(|p| p.id.clone());
                                }
                                b.cache_dirty = true;
                            }
                        }
                    });

                let cur_prof_lbl = b
                    .spec
                    .profile_id
                    .as_deref()
                    .and_then(|id| db.profile_by_id(id))
                    .map(|p| p.label.clone())
                    .unwrap_or_else(|| "Any Base".into());
                let profs = db.profiles_in_group(&b.spec.group);
                egui::ComboBox::from_id_salt("poedb_profile")
                    .width(185.0)
                    .selected_text(&cur_prof_lbl)
                    .show_ui(ui, |ui| {
                        if b.spec.group == "All"
                            && ui
                                .selectable_label(b.spec.profile_id.is_none(), "Any Base")
                                .clicked()
                        {
                            b.spec.profile_id = None;
                            b.spec.base_name = None;
                            b.cache_dirty = true;
                        }
                        for p in &profs {
                            let sel = b.spec.profile_id.as_deref() == Some(p.id.as_str());
                            if ui.selectable_label(sel, &p.label).clicked() {
                                b.spec.profile_id = Some(p.id.clone());
                                b.spec.base_name = None;
                                b.cache_dirty = true;
                            }
                        }
                    });

                let ilvl_lbl = b
                    .spec
                    .ilvl
                    .map(|i| format!("ilvl {i}"))
                    .unwrap_or_else(|| "ilvl Any".into());
                egui::ComboBox::from_id_salt("poedb_ilvl")
                    .width(74.0)
                    .selected_text(&ilvl_lbl)
                    .show_ui(ui, |ui| {
                        for &il in ILVL_CHOICES {
                            let lbl = il
                                .map(|i| format!("ilvl {i}"))
                                .unwrap_or_else(|| "ilvl Any".into());
                            if ui.selectable_label(b.spec.ilvl == il, lbl).clicked() {
                                b.spec.ilvl = il;
                                b.cache_dirty = true;
                            }
                        }
                    });

                ui.label(RichText::new("Inf:").color(c_muted).size(12.0));
                for &(ikey, short_i, _) in INFLUENCE_KEYS {
                    let on = b.spec.influences.iter().any(|x| x == ikey);
                    if badge_button(ui, short_i, if on { c_warn } else { c_muted }, on)
                        .on_hover_text(format!("Toggle {ikey} influenced mod pool"))
                        .clicked()
                    {
                        b.toggle_influence(ikey);
                    }
                }
            });

            ui.add_space(3.0);

            // Row 3: Goal (AND/OR) + Default Tier + pDPS + Group A/B/C + Options
            ui.horizontal(|ui| {
                let multi_grp = b.spec.distinct_want_groups().len() >= 2;
                ui.label(RichText::new("Goal:").color(c_muted).size(12.0));
                if badge_button(
                    ui,
                    b.spec.match_logic.label_for_groups(multi_grp),
                    c_pri,
                    true,
                )
                .on_hover_text("Click to cycle OR / AND / 2+ / 3+ boolean goal")
                .clicked()
                {
                    b.spec.match_logic = b.spec.match_logic.next();
                }

                let tier_on = b.spec.default_max_tier.is_some();
                let t_lbl = format!("MaxTier {}", format_tier(b.spec.default_max_tier));
                if badge_button(ui, &t_lbl, if tier_on { c_warn } else { c_muted }, tier_on)
                    .on_hover_text(
                        "Set max tier for all Want mods (clamped to each mod's real tiers; click a chip to override)",
                    )
                    .clicked()
                {
                    b.cycle_default_tier(&db);
                }

                let d_lbl = b
                    .spec
                    .min_pdps
                    .map(|d| format!("pDPS {d}+"))
                    .unwrap_or_else(|| "pDPS Off".into());
                if badge_button(
                    ui,
                    &d_lbl,
                    if b.spec.min_pdps.is_some() {
                        c_pri
                    } else {
                        c_muted
                    },
                    b.spec.min_pdps.is_some(),
                )
                .clicked()
                {
                    b.cycle_pdps();
                }

                ui.label(RichText::new("Grp:").color(c_muted).size(12.0));
                for &gch in MOD_GROUPS {
                    let on = b.active_mod_group == gch;
                    if badge_button(ui, &gch.to_string(), if on { c_pri } else { c_muted }, on)
                        .on_hover_text("Target boolean group (A/B/C) for clicked mods")
                        .clicked()
                    {
                        b.active_mod_group = gch;
                    }
                }

                let aug_on = b.spec.has_orb(CraftOrb::Aug);
                ui.checkbox(
                    &mut b.spec.smart_aug,
                    RichText::new("SmartAug")
                        .size(11.5)
                        .color(if aug_on { c_txt } else { c_muted }),
                )
                .on_hover_text(
                    "Only Augment when the open Magic slot (prefix/suffix) can roll a wanted mod",
                );
                ui.checkbox(
                    &mut b.spec.include_fractured,
                    RichText::new("Frac").size(11.5),
                )
                .on_hover_text("Allow fractured mods to count toward recipe matches");
            });

            ui.add_space(3.0);

            // Row 3b: Base name + Trade actions (Buy Base / ROI search)
            ui.horizontal(|ui| {
                ui.label(RichText::new("Trade:").color(c_muted).size(12.0));
                let base_names: Vec<String> = if let Some(pid) = b.spec.profile_id.as_deref() {
                    db.base_names_for_profile_family(pid)
                } else {
                    db.base_names_for_group(&b.spec.group)
                };
                let current_base = b.spec.base_name.clone().unwrap_or_default();
                let combo_label = if current_base.is_empty() {
                    if base_names.is_empty() {
                        "Pick base (scan/select profile)".to_string()
                    } else {
                        "Pick base...".to_string()
                    }
                } else {
                    current_base.clone()
                };
                let popup_id = ui.make_persistent_id("builder_trade_base_popup");
                let btn = ui.add(egui::Button::new(combo_label).min_size(egui::vec2(180.0, 0.0)));
                if btn.clicked() {
                    ui.memory_mut(|mem| mem.toggle_popup(popup_id));
                }
                egui::popup_below_widget(ui, popup_id, &btn, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                    ui.set_min_width(220.0);
                    let search_id = ui.id().with("builder_base_search");
                    let mut q = ui.data_mut(|d| d.get_temp::<String>(search_id).unwrap_or_default());
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut q)
                            .hint_text("Search base...")
                            .desired_width(210.0),
                    );
                    if q.is_empty() {
                        resp.request_focus();
                    }
                    ui.separator();
                    ui.data_mut(|d| d.insert_temp(search_id, q.clone()));
                    let ql = q.trim().to_ascii_lowercase();
                    if ui
                        .selectable_label(b.spec.base_name.is_none(), "Any / no specific base")
                        .clicked()
                    {
                        b.spec.base_name = None;
                        ui.memory_mut(|mem| mem.close_popup());
                    }
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for bn in base_names.iter().filter(|n| ql.is_empty() || n.to_ascii_lowercase().contains(&ql)) {
                            let sel = b.spec.base_name.as_deref() == Some(bn.as_str());
                            if ui.selectable_label(sel, bn).clicked() {
                                b.spec.base_name = Some(bn.clone());
                                ui.memory_mut(|mem| mem.close_popup());
                            }
                        }
                    });
                });

                let league = trade::normalize_league(&trade_league_cfg);
                let base_for_trade = b.spec.base_name.clone().or_else(|| {
                    b.spec
                        .profile_id
                        .as_deref()
                        .and_then(|pid| db.sole_base_name_for_profile(pid))
                });
                let buy_enabled = base_for_trade.is_some();
                if badge_button(ui, "Buy Base", if buy_enabled { c_pri } else { c_muted }, buy_enabled)
                    .on_hover_text("Open PoE trade search for this base type")
                    .clicked()
                {
                    if let Some(ref base) = base_for_trade {
                        let url = trade::buy_base_trade_url(&league, base, b.spec.ilvl);
                        match trade::open_url(&url) {
                            Ok(()) => {
                                b.msg = format!("Opened PoE Trade for {base} ({league})");
                                b.is_error = false;
                            }
                            Err(e) => {
                                b.msg = e;
                                b.is_error = true;
                            }
                        }
                    } else {
                        b.msg = "Pick a specific base name to open trade search".into();
                        b.is_error = true;
                    }
                }

                // ROI search: map wanted mods via cached trade stats.
                let wanted_count = b.spec.mods.iter().filter(|m| m.role == ModRole::Want).count();
                let roi_enabled = base_for_trade.is_some() && wanted_count > 0;
                if badge_button(ui, "Check ROI", if roi_enabled { c_sec } else { c_muted }, roi_enabled)
                    .on_hover_text("Open PoE trade search for listings matching this craft's wanted mods (ROI check)")
                    .clicked()
                {
                    if let Some(ref base) = base_for_trade {
                        let stats_path = trade::default_trade_stats_file();
                        let mut idx = trade::TradeStatsIndex::load_from_file(&stats_path);
                        let mut sync_err: Option<String> = None;
                        if idx.is_none() {
                            b.msg = "Fetching PoE trade stats for mod mapping...".into();
                            b.is_error = false;
                            match trade::sync_trade_stats_to_file(&stats_path) {
                                Ok(n) => {
                                    idx = trade::TradeStatsIndex::load_from_file(&stats_path);
                                    let _ = n;
                                }
                                Err(e) => {
                                    sync_err = Some(e);
                                }
                            }
                        }
                        let build = trade::build_roi_trade_url(
                            &league,
                            Some(base.as_str()),
                            &b.spec,
                            |label, regex| idx.as_ref().and_then(|i| i.resolve(label, regex)),
                        );
                        match trade::open_url(&build.url) {
                            Ok(()) => {
                                let mapped = build.mapped_mods.len();
                                let unmapped = build.unmapped_mods.len();
                                if let Some(e) = sync_err {
                                    b.msg = format!("Trade stats sync failed ({}). Opened base search for {} — no mods auto-mapped.", e, base);
                                    b.is_error = true;
                                } else if unmapped == 0 && mapped > 0 {
                                    b.msg = format!("Opened ROI trade search for {base} ({mapped} mod filters mapped, {league})");
                                    b.is_error = false;
                                } else if mapped == 0 {
                                    let preview = build.unmapped_mods.iter().take(4).cloned().collect::<Vec<_>>().join("; ");
                                    b.msg = format!("Opened trade for {base} ({league}) but 0 mods mapped. Wanted: {preview}");
                                    b.is_error = true;
                                } else {
                                    let preview = build.unmapped_mods.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
                                    b.msg = format!("Opened ROI trade search for {base} ({mapped} mapped, {unmapped} unmapped: {preview})");
                                    b.is_error = true;
                                }
                            }
                            Err(e) => {
                                b.msg = e;
                                b.is_error = true;
                            }
                        }
                    } else {
                        b.msg = "Pick a specific base name before checking ROI on trade".into();
                        b.is_error = true;
                    }
                }

                if neutral_button(ui, "Sync Trade Stats", c_muted)
                    .on_hover_text("Download PoE trade stat IDs (used to map mods for ROI search). Cached locally.")
                    .clicked()
                {
                    let stats_path = trade::default_trade_stats_file();
                    match trade::sync_trade_stats_to_file(&stats_path) {
                        Ok(n) => {
                            b.msg = format!("Synced {n} trade stats (cached)");
                            b.is_error = false;
                        }
                        Err(e) => {
                            b.msg = format!("Trade stats sync failed: {e}");
                            b.is_error = true;
                        }
                    }
                }
            });

            ui.add_space(4.0);

            // Row 4: Fixed-height Selected Mod Chips tray (internal vertical scroll if >2 rows)
            let mut del_chip: Option<usize> = None;
            egui::Frame::NONE
                .fill(c_card)
                .stroke(Stroke::new(1.0, c_border))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("builder_chips_scroll")
                        .min_scrolled_height(26.0)
                        .max_height(54.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if b.spec.mods.is_empty() {
                                    ui.label(
                                        RichText::new(format!(
                                            "No mods selected — left-click below for Want (Group {}), right-click for ! Exclude",
                                            b.active_mod_group
                                        ))
                                        .color(c_muted)
                                        .size(11.5),
                                    );
                                } else {
                                    let def_tier = b.spec.default_max_tier;
                                    let cur_ilvl = b.spec.ilvl;
                                    for (idx, m) in b.spec.mods.iter_mut().enumerate() {
                                        let is_want = m.role == ModRole::Want;
                                        let entry = db.mod_by_id(&m.id);
                                        let has_elev = entry.is_some_and(|e| e.elevated.is_some());
                                        let is_t0_target = is_want && m.max_tier == Some(0);
                                        let chip_col = if !is_want {
                                            c_err
                                        } else if is_t0_target {
                                            c_elev
                                        } else {
                                            c_pri
                                        };
                                        let chip_bg = Color32::from_rgba_unmultiplied(
                                            chip_col.r(),
                                            chip_col.g(),
                                            chip_col.b(),
                                            22,
                                        );
                                        let chip_stroke = Stroke::new(
                                            1.0,
                                            Color32::from_rgba_unmultiplied(
                                                chip_col.r(),
                                                chip_col.g(),
                                                chip_col.b(),
                                                125,
                                            ),
                                        );
                                        egui::Frame::NONE
                                            .fill(chip_bg)
                                            .stroke(chip_stroke)
                                            .corner_radius(CornerRadius::same(5))
                                            .inner_margin(Margin::symmetric(5, 2))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    if is_want {
                                                        let g_col = match m.group {
                                                            'B' => c_ter,
                                                            'C' => c_warn,
                                                            _ => c_pri,
                                                        };
                                                        let g_resp = ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new(m.group.to_string())
                                                                        .color(g_col)
                                                                        .size(10.5)
                                                                        .strong(),
                                                                )
                                                                .fill(Color32::from_rgba_unmultiplied(
                                                                    g_col.r(),
                                                                    g_col.g(),
                                                                    g_col.b(),
                                                                    32,
                                                                ))
                                                                .stroke(Stroke::NONE)
                                                                .min_size(egui::vec2(16.0, 16.0))
                                                                .corner_radius(CornerRadius::same(3)),
                                                            )
                                                            .on_hover_text(
                                                                "Click to move between Group A / B / C",
                                                            );
                                                        if g_resp.clicked() {
                                                            m.group = next_mod_group(m.group);
                                                        }
                                                    }
                                                    if has_elev {
                                                        micro_pill(ui, "ELEV", c_elev, true);
                                                    }
                                                    let tier_txt = format_tier_for_entry(
                                                        m.max_tier,
                                                        entry,
                                                        cur_ilvl,
                                                    );
                                                    let lbl = if is_want {
                                                        format!(
                                                            "{} · {}",
                                                            short_mod_label(&m.label),
                                                            tier_txt
                                                        )
                                                    } else {
                                                        format!("! {}", short_mod_label(&m.label))
                                                    };
                                                    let resp = ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new(&lbl)
                                                                    .color(chip_col)
                                                                    .size(11.5),
                                                            )
                                                            .fill(Color32::TRANSPARENT)
                                                            .stroke(Stroke::NONE)
                                                            .min_size(egui::vec2(0.0, 16.0)),
                                                        )
                                                        .on_hover_ui(|ui| {
                                                            ui.label(
                                                                RichText::new(&m.label)
                                                                    .color(chip_col)
                                                                    .strong(),
                                                            );
                                                            ui.label(
                                                                RichText::new(
                                                                    "Left-click: cycle valid tiers · Right-click: flip Want/Exclude",
                                                                )
                                                                .color(c_muted)
                                                                .size(10.5),
                                                            );
                                                            if let Some(e) = entry {
                                                                if let Some(ref elev_desc) = e.elevated {
                                                                    ui.add_space(3.0);
                                                                    ui.horizontal_wrapped(|ui| {
                                                                        micro_pill(
                                                                            ui,
                                                                            "T0 ELEV",
                                                                            c_elev,
                                                                            true,
                                                                        );
                                                                        ui.label(
                                                                            RichText::new(elev_desc)
                                                                                .color(c_elev)
                                                                                .size(11.0)
                                                                                .strong(),
                                                                        );
                                                                    });
                                                                }
                                                                ui.separator();
                                                                for tr in e.tiers.iter().take(10) {
                                                                    let blocked = cur_ilvl
                                                                        .is_some_and(|il| tr.ilvl > il);
                                                                    let accepted = !blocked
                                                                        && m.max_tier
                                                                            .is_none_or(|mt| tr.tier <= mt);
                                                                    let val_s = if tr.values.is_empty() {
                                                                        String::new()
                                                                    } else {
                                                                        format!("  ({})", tr.values)
                                                                    };
                                                                    let suffix = if blocked {
                                                                        "  (ilvl too low)"
                                                                    } else {
                                                                        ""
                                                                    };
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "T{:<2} {:<16} i{:<3}{val_s}{suffix}",
                                                                            tr.tier, tr.name, tr.ilvl
                                                                        ))
                                                                        .color(if accepted {
                                                                            c_pri
                                                                        } else {
                                                                            c_muted
                                                                        })
                                                                        .monospace()
                                                                        .size(11.0),
                                                                    );
                                                                }
                                                            }
                                                        });
                                                    if resp.clicked() && is_want {
                                                        m.max_tier = next_tier_for_entry(
                                                            m.max_tier,
                                                            entry,
                                                            cur_ilvl,
                                                        );
                                                    } else if resp.secondary_clicked() {
                                                        if is_want {
                                                            m.role = ModRole::Exclude;
                                                            m.max_tier = None;
                                                        } else {
                                                            m.role = ModRole::Want;
                                                            m.max_tier = clamp_tier_for_entry(
                                                                def_tier,
                                                                entry,
                                                                cur_ilvl,
                                                            );
                                                        }
                                                    }
                                                    let x_resp = ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("×")
                                                                    .color(c_muted)
                                                                    .size(12.0),
                                                            )
                                                            .fill(Color32::TRANSPARENT)
                                                            .stroke(Stroke::NONE)
                                                            .min_size(egui::vec2(14.0, 16.0)),
                                                        )
                                                        .on_hover_text("Remove mod");
                                                    if x_resp.clicked() {
                                                        del_chip = Some(idx);
                                                    }
                                                });
                                            });
                                    }
                                }
                            });
                        });
                });
            if let Some(i) = del_chip {
                b.spec.mods.remove(i);
            }

            ui.add_space(4.0);

            // Row 5: Search bar + Kind Filter + Inline Custom Mod bar
            ui.horizontal(|ui| {
                ui.label(RichText::new("Find:").color(c_muted).size(12.0));
                let s_resp = ui.add_sized(
                    [280.0, 22.0],
                    egui::TextEdit::singleline(&mut b.search_query)
                        .hint_text("Search mods (phys, #spd, #elev, onslaught)..."),
                );
                if s_resp.changed() {
                    b.cache_dirty = true;
                }
                let k_lbl = match b.kind_filter.as_deref() {
                    Some("prefix") => "Prefix",
                    Some("suffix") => "Suffix",
                    _ => "All",
                };
                if badge_button(
                    ui,
                    k_lbl,
                    if b.kind_filter.is_some() { c_ter } else { c_muted },
                    b.kind_filter.is_some(),
                )
                .clicked()
                {
                    b.cycle_kind_filter();
                }
                if badge_button(
                    ui,
                    "Show blocked",
                    if b.show_blocked { c_warn } else { c_muted },
                    b.show_blocked,
                )
                .on_hover_text("Show unavailable mods with reason (ilvl/influence/base/domain)")
                .clicked()
                {
                    b.show_blocked = !b.show_blocked;
                    b.cache_dirty = true;
                }

                ui.separator();

                let cmode = if b.custom_is_regex { "regex" } else { "plain" };
                if badge_button(
                    ui,
                    cmode,
                    if b.custom_is_regex { c_pri } else { c_muted },
                    b.custom_is_regex,
                )
                .clicked()
                {
                    b.custom_is_regex = !b.custom_is_regex;
                }
                let cw = (ui.available_width() - 56.0).max(80.0);
                let c_resp = ui.add_sized(
                    [cw, 22.0],
                    egui::TextEdit::singleline(&mut custom_buf)
                        .hint_text("Custom mod text/regex..."),
                );
                let add_clicked = neutral_button(ui, "+ Add", c_txt).clicked()
                    || (c_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                if add_clicked && !custom_buf.trim().is_empty() {
                    match b.add_custom_mod(&custom_buf) {
                        Ok(()) => custom_buf.clear(),
                        Err(e) => {
                            b.msg = e;
                            b.is_error = true;
                        }
                    }
                }
            });

            b.ensure_search(&db);
            st.custom_mod_buf = custom_buf;
        });

    // ------------------------------------------------------------------
    // Fixed Bottom Panel: Live Compiled Summary + Roll Odds + Stop Logic
    // ------------------------------------------------------------------
    let (line1, line2, l1_col) = {
        let st = app.state.lock().unwrap();
        if let Some(ref b) = st.builder {
            let odds_s = b
                .estimate_odds(&db)
                .and_then(|o| o.avg_alts_any1)
                .map(|n| format!(" · Est: ~1 in {n} Alts"))
                .unwrap_or_default();
            let want_prefixes = b
                .spec
                .mods
                .iter()
                .filter(|m| m.role == crate::recipe_builder::ModRole::Want && m.kind == "prefix")
                .count();
            let want_suffixes = b
                .spec
                .mods
                .iter()
                .filter(|m| m.role == crate::recipe_builder::ModRole::Want && m.kind == "suffix")
                .count();
            let approx_s = if b.spec.profile_id.is_none() {
                " · weights/availability approximate (no base)"
            } else {
                ""
            };
            let (l1, l1_c) = if !b.msg.is_empty() {
                (b.msg.clone(), if b.is_error { c_err } else { c_sec })
            } else if let Some(warn_msg) = b.spec.combo_warning() {
                (
                    warn_msg.to_string(),
                    if b.spec.orbs.is_empty() {
                        c_err
                    } else {
                        c_warn
                    },
                )
            } else {
                (
                    format!(
                        "{} · {} want, {} exclude (P {} / S {}) · {} matching mods{}{}",
                        b.spec.orbs_label(),
                        b.spec.want_mods().len(),
                        b.spec.exclude_mods().len(),
                        want_prefixes,
                        want_suffixes,
                        b.cached_hits.len(),
                        odds_s,
                        approx_s,
                    ),
                    c_pri,
                )
            };
            let l2 = format!(
                "{}  |  {}",
                b.spec.preview_stop_text(),
                b.spec.flow_summary()
            );
            (l1, l2, l1_c)
        } else {
            (String::new(), String::new(), c_muted)
        }
    };

    egui::TopBottomPanel::bottom("builder_bottom_panel")
        .resizable(false)
        .min_height(48.0)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(c_hdr)
                .stroke(Stroke::new(1.0, c_border))
                .inner_margin(Margin::symmetric(10, 6)),
        )
        .show(ctx, |ui| {
            ui.add(egui::Label::new(RichText::new(line1).color(l1_col).size(11.5)).wrap());
            ui.add(egui::Label::new(RichText::new(line2).color(c_txt).size(11.5)).wrap());
        });

    // ------------------------------------------------------------------
    // Central Panel: Scrollable PoEDB Mod Pool (fills exact middle height)
    // ------------------------------------------------------------------
    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(c_bg)
                .inner_margin(Margin::symmetric(10, 6)),
        )
        .show(ctx, |ui| {
            let mut st = app.state.lock().unwrap();
            let Some(ref mut b) = st.builder else {
                return;
            };
            let mut toggle_db: Option<(usize, ModRole)> = None;
            let mut toggle_scan: Option<(usize, ModRole)> = None;

            egui::ScrollArea::vertical()
                .id_salt("poedb_mod_pool")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Scanned mods from F9 first
                    for (sidx, sc) in b.scanned_mods.iter().enumerate() {
                        let sid = format!("scan:{}", crate::recipe_builder::slugify_id(&sc.label));
                        let sel_role = b.spec.mods.iter().find(|m| m.id == sid).map(|m| m.role);
                        let row_id = ui.make_persistent_id(("scan_row", sidx));
                        let was_hovered = ui
                            .ctx()
                            .data(|d| d.get_temp::<bool>(row_id))
                            .unwrap_or(false);
                        let (row_bg, row_stroke) = match sel_role {
                            Some(ModRole::Want) => (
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
                            ),
                            Some(ModRole::Exclude) => (
                                c_sel,
                                Stroke::new(
                                    1.0,
                                    Color32::from_rgba_unmultiplied(
                                        c_err.r(),
                                        c_err.g(),
                                        c_err.b(),
                                        75,
                                    ),
                                ),
                            ),
                            None if was_hovered => (c_hover, Stroke::new(1.0, c_border)),
                            None => (Color32::TRANSPARENT, Stroke::new(1.0, Color32::TRANSPARENT)),
                        };
                        let f_resp = egui::Frame::NONE
                            .fill(row_bg)
                            .stroke(row_stroke)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin {
                                left: 8,
                                right: 4,
                                top: 2,
                                bottom: 2,
                            })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    let mark = match sel_role {
                                        Some(ModRole::Want) => ("+", c_sec),
                                        Some(ModRole::Exclude) => ("!", c_err),
                                        None => ("·", c_subtle),
                                    };
                                    ui.label(RichText::new(mark.0).color(mark.1).strong());
                                    micro_pill(ui, "SCAN", c_ter, true);
                                    let kcol = if sc.kind == "prefix" { c_pri } else { c_ter };
                                    let klbl = if sc.kind == "prefix" { "P" } else { "S" };
                                    micro_pill(ui, klbl, kcol, true);
                                    let resp = ui.add(
                                        egui::Button::new(
                                            RichText::new(&sc.label).color(c_txt).size(12.0),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE)
                                        .truncate(),
                                    );
                                    if resp.clicked() {
                                        toggle_scan = Some((sidx, ModRole::Want));
                                    } else if resp.secondary_clicked() {
                                        toggle_scan = Some((sidx, ModRole::Exclude));
                                    }
                                });
                            });
                        let r = f_resp.response.rect;
                        let hovered = ui.rect_contains_pointer(r);
                        ui.ctx().data_mut(|d| d.insert_temp(row_id, hovered));
                        if let Some(role) = sel_role {
                            paint_left_accent(
                                ui,
                                r,
                                if role == ModRole::Want { c_pri } else { c_err },
                            );
                        }
                    }

                    // RePoE ModDb hits (capped at 250 visible rows for crisp scrolling)
                    for hit in b.cached_hits.iter().take(250) {
                        let entry = &db.mods[hit.entry_idx];
                        let sel_role = b
                            .spec
                            .mods
                            .iter()
                            .find(|m| m.id == entry.id)
                            .map(|m| m.role);
                        let row_id = ui.make_persistent_id(("mod_row", hit.entry_idx));
                        let was_hovered = ui
                            .ctx()
                            .data(|d| d.get_temp::<bool>(row_id))
                            .unwrap_or(false);
                        let blocked = !hit.available;
                        let (row_bg, row_stroke) = match sel_role {
                            Some(ModRole::Want) => (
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
                            ),
                            Some(ModRole::Exclude) => (
                                c_sel,
                                Stroke::new(
                                    1.0,
                                    Color32::from_rgba_unmultiplied(
                                        c_err.r(),
                                        c_err.g(),
                                        c_err.b(),
                                        75,
                                    ),
                                ),
                            ),
                            None if was_hovered => (c_hover, Stroke::new(1.0, c_border)),
                            None => (Color32::TRANSPARENT, Stroke::new(1.0, Color32::TRANSPARENT)),
                        };

                        let f_resp = egui::Frame::NONE
                            .fill(row_bg)
                            .stroke(row_stroke)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin {
                                left: 8,
                                right: 5,
                                top: 2,
                                bottom: 2,
                            })
                            .show(ui, |ui| {
                                let dim = blocked && sel_role.is_none();
                                split_row(
                                    ui,
                                    23.0,
                                    340.0,
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let mark = match sel_role {
                                            Some(ModRole::Want) => ("+", c_sec),
                                            Some(ModRole::Exclude) => ("!", c_err),
                                            None if blocked => ("×", c_muted),
                                            None => ("·", c_subtle),
                                        };
                                        ui.label(RichText::new(mark.0).color(mark.1).strong());
                                        let (klbl, kcol) = if entry.kind == "prefix" {
                                            ("P", c_pri)
                                        } else {
                                            ("S", c_ter)
                                        };
                                        micro_pill(ui, klbl, kcol, !dim);
                                        if entry.source != "base" {
                                            let s2: String = entry
                                                .source
                                                .chars()
                                                .take(2)
                                                .collect::<String>()
                                                .to_ascii_uppercase();
                                            micro_pill(ui, &s2, c_warn, !dim);
                                        }
                                        if entry.elevated.is_some() {
                                            micro_pill(ui, "ELEV", c_elev, !dim);
                                        }
                                        if let Some(reason) = hit.blocked_reason {
                                            micro_pill(ui, reason.badge(), c_err, true);
                                        }

                                        // Clear tier pill right on the row
                                        let (tier_pill, tier_col) = if entry.tiers.len() <= 1 {
                                            ("1T".to_string(), if dim { c_muted } else { c_sec })
                                        } else if hit.top_tier_num > 1 {
                                            (
                                                format!(
                                                    "T{}–T{}",
                                                    hit.top_tier_num,
                                                    entry.tiers.len()
                                                ),
                                                if dim { c_muted } else { c_warn },
                                            )
                                        } else {
                                            (
                                                format!("T1–T{}", entry.tiers.len()),
                                                if dim { c_muted } else { c_tier_hi },
                                            )
                                        };
                                        micro_pill(ui, &tier_pill, tier_col, !dim);

                                        let label_col = if dim { c_muted } else { c_txt };
                                        let resp = ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(&entry.label)
                                                        .color(label_col)
                                                        .size(12.0),
                                                )
                                                .fill(Color32::TRANSPARENT)
                                                .stroke(Stroke::NONE)
                                                .truncate(),
                                            )
                                            .on_hover_ui(|ui| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{} ({})",
                                                        entry.label, entry.kind
                                                    ))
                                                    .color(if dim { c_warn } else { c_pri })
                                                    .strong(),
                                                );
                                                if let Some(reason) = hit.blocked_reason {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "Blocked: {}",
                                                            reason.label()
                                                        ))
                                                        .color(c_err)
                                                        .size(11.0),
                                                    );
                                                } else {
                                                    ui.label(
                                                        RichText::new("Available for selected base/ilvl/influences")
                                                            .color(c_sec)
                                                            .size(11.0),
                                                    );
                                                }
                                                let w_txt = hit
                                                    .resolved_weight
                                                    .map(|w| w.to_string())
                                                    .unwrap_or_else(|| "-".to_string());
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Source: {} · Tags: {} · Resolved weight: {}",
                                                        entry.source,
                                                        entry.mod_tags.join(", "),
                                                        w_txt
                                                    ))
                                                    .color(c_muted)
                                                    .size(11.0),
                                                );
                                                if let Some(ref elev_desc) = entry.elevated {
                                                    ui.add_space(3.0);
                                                    ui.horizontal_wrapped(|ui| {
                                                        micro_pill(ui, "ELEVATED T0", c_elev, true);
                                                        ui.label(
                                                            RichText::new(elev_desc)
                                                                .color(c_elev)
                                                                .size(11.0)
                                                                .strong(),
                                                        );
                                                    });
                                                }
                                                ui.separator();
                                                for tr in entry.tiers.iter().take(12) {
                                                    let ilvl_blocked =
                                                        b.spec.ilvl.is_some_and(|il| tr.ilvl > il);
                                                    let suffix = if ilvl_blocked {
                                                        "  (ilvl too low)"
                                                    } else {
                                                        ""
                                                    };
                                                    let val_s = if tr.values.is_empty() {
                                                        String::new()
                                                    } else {
                                                        format!("  ({})", tr.values)
                                                    };
                                                    let tr_col = if ilvl_blocked {
                                                        c_muted
                                                    } else if tr.tier == 1 {
                                                        c_pri
                                                    } else {
                                                        c_txt
                                                    };
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "T{:<2} {:<16} i{:<3} w={:<4}{val_s}{suffix}",
                                                            tr.tier, tr.name, tr.ilvl, tr.weight
                                                        ))
                                                        .color(tr_col)
                                                        .monospace()
                                                        .size(11.0),
                                                    );
                                                }
                                            });

                                        if !blocked {
                                            if resp.clicked() {
                                                toggle_db = Some((hit.entry_idx, ModRole::Want));
                                            } else if resp.secondary_clicked() {
                                                toggle_db = Some((hit.entry_idx, ModRole::Exclude));
                                            }
                                        }
                                    },
                                    |ui| {
                                        let top_val = if hit.top_tier_values.is_empty() {
                                            hit.top_tier_name.clone()
                                        } else {
                                            format!(
                                                "{} ({})",
                                                hit.top_tier_name, hit.top_tier_values
                                            )
                                        };
                                        let w_txt = hit
                                            .resolved_weight
                                            .map(|w| format!("w{}", w))
                                            .unwrap_or_else(|| "w-".to_string());
                                        let tier_summary = if hit.eligible_tiers == 0 {
                                            format!("No tier <= ilvl · {} · {}", top_val, w_txt)
                                        } else {
                                            format!("{top_val} · i{} · {}", hit.top_tier_ilvl, w_txt)
                                        };
                                        ui.label(
                                            RichText::new(tier_summary)
                                                .color(if dim { c_subtle } else { c_muted })
                                                .size(11.0),
                                        );
                                        if let Some(reason) = hit.blocked_reason {
                                            ui.label(
                                                RichText::new(format!("blocked: {}", reason.badge()))
                                                    .color(c_err)
                                                    .size(10.5),
                                            );
                                        } else {
                                            for tag in entry.mod_tags.iter().take(2) {
                                                ui.label(
                                                    RichText::new(format!("#{tag}"))
                                                        .color(c_tag)
                                                        .size(10.5),
                                                );
                                            }
                                        }
                                    },
                                );
                            });
                        let r = f_resp.response.rect;
                        let hovered = ui.rect_contains_pointer(r);
                        ui.ctx().data_mut(|d| d.insert_temp(row_id, hovered));
                        if let Some(role) = sel_role {
                            paint_left_accent(
                                ui,
                                r,
                                if role == ModRole::Want { c_pri } else { c_err },
                            );
                        } else if blocked && hovered {
                            paint_left_accent(ui, r, c_muted);
                        }
                    }
                });

            if let Some((eidx, role)) = toggle_db {
                b.toggle_db_mod(&db, eidx, role);
            }
            if let Some((sidx, role)) = toggle_scan {
                b.toggle_scanned_mod(sidx, role);
            }
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        do_cancel = true;
    }

    if do_cancel {
        app.stop_worker();
        app.set_hotkeys("idle");
        app.state.lock().unwrap().builder = None;
    }
    if do_save {
        app.save_builder();
    }
    if do_scan {
        app.start_builder_scan();
    }
    if do_sync_db {
        app.start_sync_db();
    }
}
