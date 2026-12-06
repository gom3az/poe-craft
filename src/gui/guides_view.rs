//! Native `egui` Crafting Guides view: searchable library of built-in & custom
//! Path of Exile crafting guides, interactive progress checklists, custom guide
//! editor, and one-click handoff into the Visual Recipe Builder or Quick Roll tabs.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};

use crate::gui::{
    PoeCraftApp, UiTone, badge_button, danger_button, ghost_button, micro_pill, neutral_button,
    paint_left_accent, primary_button, rgb_to_c32, split_row,
};
use crate::guides::{
    CraftingGuide, GuideCategory, GuideStep, GuideStepAction, RoiModSpec, save_guides_store,
};
use crate::matcher::MatchMode;
use crate::recipe_builder::ModRole;
use crate::workflow::{ItemCheckSpec, ItemSlot, ManualStepKind, ModCheck, WorkflowStepKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorAutoMode {
    #[default]
    None,
    Preserved,
    ManualWait,
    EnsureInfluence,
    CombineItems,
    RollQuick,
}

impl EditorAutoMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "No Auto",
            Self::Preserved => "Builder Roll (Preserved)",
            Self::ManualWait => "Manual Wait + Check",
            Self::EnsureInfluence => "Ensure Influence",
            Self::CombineItems => "Combine (Awakener)",
            Self::RollQuick => "Quick Orb Roll",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GuideEditorStep {
    pub title: String,
    pub detail: String,
    pub tip: String,
    pub orbs_csv: String,
    pub preserved_action: Option<GuideStepAction>,
    pub preserved_automation: Option<WorkflowStepKind>,
    pub auto_mode: EditorAutoMode,
    pub auto_slot: ItemSlot,
    pub auto_manual_kind: ManualStepKind,
    pub auto_influence: String,
    pub auto_quick_orb: String,
    pub auto_verify_regex: String,
}

impl GuideEditorStep {
    fn effective_automation(&self) -> Option<WorkflowStepKind> {
        match self.auto_mode {
            EditorAutoMode::None => None,
            EditorAutoMode::Preserved => self.preserved_automation.clone(),
            EditorAutoMode::ManualWait => {
                let rx = self.auto_verify_regex.trim();
                let verify = if rx.is_empty() {
                    None
                } else {
                    Some(ItemCheckSpec {
                        required_mods: vec![ModCheck::simple(rx, rx)],
                        ..Default::default()
                    })
                };
                Some(WorkflowStepKind::ManualWait {
                    slot: self.auto_slot,
                    kind: self.auto_manual_kind,
                    verify,
                })
            }
            EditorAutoMode::EnsureInfluence => Some(WorkflowStepKind::EnsureInfluence {
                slot: self.auto_slot,
                influence: if self.auto_influence.trim().is_empty() {
                    "hunter".into()
                } else {
                    self.auto_influence.trim().to_ascii_lowercase()
                },
            }),
            EditorAutoMode::CombineItems => Some(WorkflowStepKind::CombineItems {
                orb: "awakener".into(),
                donor_verify: None,
                target_verify: None,
                post_verify: None,
            }),
            EditorAutoMode::RollQuick => Some(WorkflowStepKind::RollQuick {
                slot: self.auto_slot,
                currency_slot: if self.auto_quick_orb.trim().is_empty() {
                    "alt".into()
                } else {
                    self.auto_quick_orb.trim().to_ascii_lowercase()
                },
                regex: self.auto_verify_regex.trim().to_string(),
                mode: MatchMode::Mods,
                include_fractured: false,
            }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct GuideEditorState {
    pub editing_id: Option<String>,
    pub title: String,
    pub category: GuideCategory,
    pub base_info: String,
    pub estimated_cost: String,
    pub summary: String,
    pub tags_csv: String,
    pub roi_mods: Vec<RoiModSpec>,
    pub roi_mod_search: String,
    pub steps: Vec<GuideEditorStep>,
    pub error_msg: String,
}

impl GuideEditorState {
    pub fn new_blank() -> Self {
        Self {
            editing_id: None,
            title: String::new(),
            category: GuideCategory::Custom,
            base_info: String::new(),
            estimated_cost: String::new(),
            summary: String::new(),
            tags_csv: String::new(),
            roi_mods: Vec::new(),
            roi_mod_search: String::new(),
            steps: vec![GuideEditorStep {
                title: "Step 1".into(),
                auto_influence: "hunter".into(),
                auto_quick_orb: "alt".into(),
                ..Default::default()
            }],
            error_msg: String::new(),
        }
    }

    pub fn from_guide(guide: &CraftingGuide, as_copy: bool) -> Self {
        let steps = if guide.steps.is_empty() {
            vec![GuideEditorStep::default()]
        } else {
            guide
                .steps
                .iter()
                .map(|s| {
                    let mut ed_step = GuideEditorStep {
                        title: s.title.clone(),
                        detail: s.detail.clone(),
                        tip: s.tip.clone().unwrap_or_default(),
                        orbs_csv: s.orbs.join(", "),
                        preserved_action: s.action.clone(),
                        preserved_automation: s.automation.clone(),
                        auto_influence: "hunter".into(),
                        auto_quick_orb: "alt".into(),
                        ..Default::default()
                    };
                    match &s.automation {
                        None => ed_step.auto_mode = EditorAutoMode::None,
                        Some(WorkflowStepKind::RollBuilder { .. })
                        | Some(WorkflowStepKind::ApplyOnce { .. })
                        | Some(WorkflowStepKind::BenchCraft { .. })
                        | Some(WorkflowStepKind::HarvestOpen { .. }) => {
                            ed_step.auto_mode = EditorAutoMode::Preserved;
                        }
                        Some(WorkflowStepKind::ManualWait { slot, kind, verify }) => {
                            ed_step.auto_mode = EditorAutoMode::ManualWait;
                            ed_step.auto_slot = *slot;
                            ed_step.auto_manual_kind = *kind;
                            if let Some(v) = verify
                                && let Some(m) = v.required_mods.first()
                            {
                                ed_step.auto_verify_regex = m.regex.clone();
                            }
                        }
                        Some(WorkflowStepKind::EnsureInfluence { slot, influence }) => {
                            ed_step.auto_mode = EditorAutoMode::EnsureInfluence;
                            ed_step.auto_slot = *slot;
                            ed_step.auto_influence = influence.clone();
                        }
                        Some(WorkflowStepKind::CombineItems { .. }) => {
                            ed_step.auto_mode = EditorAutoMode::CombineItems;
                        }
                        Some(WorkflowStepKind::RollQuick {
                            slot,
                            currency_slot,
                            regex,
                            ..
                        }) => {
                            ed_step.auto_mode = EditorAutoMode::RollQuick;
                            ed_step.auto_slot = *slot;
                            ed_step.auto_quick_orb = currency_slot.clone();
                            ed_step.auto_verify_regex = regex.clone();
                        }
                    }
                    ed_step
                })
                .collect()
        };
        Self {
            editing_id: if as_copy {
                None
            } else {
                Some(guide.id.clone())
            },
            title: if as_copy {
                format!("{} (Custom)", guide.title)
            } else {
                guide.title.clone()
            },
            category: if as_copy {
                GuideCategory::Custom
            } else {
                guide.category
            },
            base_info: guide.base_info.clone(),
            estimated_cost: guide.estimated_cost.clone(),
            summary: guide.summary.clone(),
            tags_csv: guide.tags.join(", "),
            roi_mods: guide.roi_mods.clone(),
            roi_mod_search: String::new(),
            steps,
            error_msg: String::new(),
        }
    }

    pub fn build_guide(&self) -> Result<CraftingGuide, String> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err("Guide title cannot be empty".into());
        }
        let mut steps = Vec::new();
        for (idx, s) in self.steps.iter().enumerate() {
            let stitle = s.title.trim();
            let sdetail = s.detail.trim();
            if stitle.is_empty() && sdetail.is_empty() {
                continue;
            }
            let orbs: Vec<String> = s
                .orbs_csv
                .split(',')
                .map(|o| o.trim().to_string())
                .filter(|o| !o.is_empty())
                .collect();
            let tip = {
                let t = s.tip.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            };
            let automation = s.effective_automation();
            steps.push(GuideStep {
                title: if stitle.is_empty() {
                    format!("Step {}", idx + 1)
                } else {
                    stitle.to_string()
                },
                detail: sdetail.to_string(),
                tip,
                orbs,
                action: s.preserved_action.clone(),
                automation,
            });
        }
        if steps.is_empty() {
            return Err("Add at least one step with a title or instructions".into());
        }
        let tags: Vec<String> = self
            .tags_csv
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let summary = {
            let s = self.summary.trim();
            if s.is_empty() {
                steps[0].title.clone()
            } else {
                s.to_string()
            }
        };
        let mut roi_mods: Vec<RoiModSpec> = Vec::new();
        for m in &self.roi_mods {
            let label = m.label.trim().to_string();
            let regex = m.regex.trim().to_string();
            if label.is_empty() && regex.is_empty() {
                continue;
            }
            let key = if !regex.is_empty() {
                regex.to_ascii_lowercase()
            } else {
                label.to_ascii_lowercase()
            };
            let dup = roi_mods.iter().any(|x: &RoiModSpec| {
                let k = if !x.regex.is_empty() {
                    x.regex.to_ascii_lowercase()
                } else {
                    x.label.to_ascii_lowercase()
                };
                k == key
            });
            if !dup {
                roi_mods.push(RoiModSpec { label, regex });
            }
        }
        Ok(CraftingGuide {
            id: self.editing_id.clone().unwrap_or_default(),
            title: title.to_string(),
            category: self.category,
            summary,
            base_info: self.base_info.trim().to_string(),
            estimated_cost: self.estimated_cost.trim().to_string(),
            tags,
            steps,
            roi_mods,
            is_builtin: false,
        })
    }
}

/// Deferred actions emitted from the Guides tab so we never hold `SharedUiState` across app methods.
#[derive(Default)]
pub struct GuidesDeferredActions {
    pub step_action: Option<GuideStepAction>,
}

fn category_color(cat: GuideCategory, t: crate::theme::HudTheme) -> Color32 {
    match cat {
        GuideCategory::Endgame => rgb_to_c32(t.elevated),
        GuideCategory::Gear => rgb_to_c32(t.primary),
        GuideCategory::Weapons => rgb_to_c32(t.error),
        GuideCategory::Jewels => rgb_to_c32(t.tertiary),
        GuideCategory::Flasks => rgb_to_c32(t.secondary),
        GuideCategory::Reference => rgb_to_c32(t.warning),
        GuideCategory::Custom => rgb_to_c32(t.primary),
    }
}

/// Renders the compact Guides toolbar inside `main_top_panel` right under the titlebar row.
pub fn draw_guides_toolbar(app: &mut PoeCraftApp, ui: &mut egui::Ui) {
    let t = app.theme;
    let c_pri = rgb_to_c32(t.primary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);

    let mut st = app.state.lock().unwrap();

    if st.guide_editor.is_some() {
        let is_edit = st
            .guide_editor
            .as_ref()
            .is_some_and(|e| e.editing_id.is_some());
        let mut do_save = false;
        let mut do_cancel = false;
        split_row(
            ui,
            24.0,
            150.0,
            |ui| {
                ui.label(
                    RichText::new(if is_edit {
                        "Edit Custom Crafting Guide"
                    } else {
                        "New Custom Crafting Guide"
                    })
                    .color(c_pri)
                    .size(12.5)
                    .strong(),
                );
                if let Some(ref ed) = st.guide_editor
                    && !ed.error_msg.is_empty()
                {
                    ui.label(RichText::new(&ed.error_msg).color(c_err).size(11.5));
                }
            },
            |ui| {
                if danger_button(ui, "Cancel", c_err).clicked() {
                    do_cancel = true;
                }
                if primary_button(ui, "Save Guide", c_pri).clicked() {
                    do_save = true;
                }
            },
        );
        if do_cancel {
            st.guide_editor = None;
        } else if do_save {
            let res = st.guide_editor.as_ref().map(GuideEditorState::build_guide);
            if let Some(Ok(guide)) = res {
                let title = guide.title.clone();
                st.guides_store.upsert_custom_guide(guide);
                let saved_id = st
                    .guides_store
                    .custom_guides
                    .iter()
                    .find(|g| g.title == title)
                    .map(|g| g.id.clone());
                let _ = save_guides_store(&st.guides_store, &st.guides_path);
                st.guide_editor = None;
                st.active_guide_id = saved_id;
                st.status_msg = format!("Saved guide '{title}'");
                st.status_tone = UiTone::Secondary;
            } else if let Some(Err(e)) = res
                && let Some(ref mut ed) = st.guide_editor
            {
                ed.error_msg = e;
            }
        }
        return;
    }

    if let Some(active_id) = st.active_guide_id.clone() {
        let all = st.guides_store.all_guides();
        if let Some(guide) = all.into_iter().find(|g| g.id == active_id) {
            let done = st.guides_store.completed_count(&guide);
            let is_auto = guide.is_automatable();
            let mut do_back = false;
            let mut do_reset = false;
            let mut do_edit = false;
            let mut do_copy = false;
            let mut do_delete = false;
            let mut do_automate = false;
            let mut do_buy_base = false;
            let mut do_roi = false;

            // Resolve trade context from guide (base/spec) for Buy Base / ROI.
            let mut trade_base: Option<String> = None;
            let mut trade_spec: Option<crate::recipe_builder::BuilderSpec> = None;
            for step in &guide.steps {
                if let Some(GuideStepAction::OpenBuilder { spec: s, .. }) = &step.action {
                    if trade_base.is_none() {
                        trade_base = s.base_name.clone();
                    }
                    if trade_spec.is_none() {
                        trade_spec = Some(s.clone());
                    }
                }
            }
            let trade_profile_id = trade_spec.as_ref().and_then(|s| s.profile_id.clone());
            let trade_base_options: Vec<String> = if let Some(pid) = trade_profile_id.as_deref() {
                st.ensure_mod_db().base_names_for_profile_family(pid)
            } else if let Some(spec) = trade_spec.as_ref() {
                // No specific profile: show all bases in group (not limited).
                st.ensure_mod_db().base_names_for_group(&spec.group)
            } else {
                Vec::new()
            };
            if trade_base.is_none() {
                if trade_base_options.len() == 1 {
                    trade_base = trade_base_options.first().cloned();
                } else if !trade_base_options.is_empty() {
                    // Try to infer from guide base_info/title text.
                    let hay = format!("{} {} {}", guide.base_info, guide.title, guide.summary).to_ascii_lowercase();
                    let mut best: Option<(String, usize)> = None;
                    for name in &trade_base_options {
                        let n = name.to_ascii_lowercase();
                        if hay.contains(&n) {
                            let score = n.len();
                            if best.as_ref().is_none_or(|(_, s)| score > *s) {
                                best = Some((name.clone(), score));
                            }
                        }
                    }
                    trade_base = best.map(|(n, _)| n);
                }
            }
            // Manual override from toolbar picker.
            if let Some(ref gb) = st.guide_trade_base {
                if !gb.trim().is_empty() {
                    trade_base = Some(gb.clone());
                }
            }
            let trade_league = crate::trade::normalize_league(&st.cfg.trade_league);
            let can_buy_base = trade_base.is_some();
            let can_roi = trade_base.is_some() && !guide.roi_trade_mods().is_empty();

            let right_w = if is_auto {
                if guide.is_builtin { 430.0 } else { 470.0 }
            } else if guide.is_builtin {
                320.0
            } else {
                360.0
            };

            split_row(
                ui,
                24.0,
                right_w,
                |ui| {
                    if neutral_button(ui, "← Guides", c_txt).clicked() {
                        do_back = true;
                    }
                    micro_pill(
                        ui,
                        guide.category.label(),
                        category_color(guide.category, t),
                        true,
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(&guide.title).color(c_txt).size(12.5).strong(),
                        )
                        .truncate(),
                    );
                    if !trade_base_options.is_empty() && trade_spec.as_ref().and_then(|s| s.base_name.clone()).is_none() {
                        let selected = st.guide_trade_base.clone().or_else(|| trade_base.clone());
                        let popup_id = ui.make_persistent_id("guide_trade_base_popup");
                        let btn = ui.add(egui::Button::new(selected.as_deref().unwrap_or("Pick base...")).min_size(egui::vec2(140.0, 0.0)));
                        if btn.clicked() {
                            ui.memory_mut(|mem| mem.toggle_popup(popup_id));
                        }
                        egui::popup_below_widget(ui, popup_id, &btn, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                            ui.set_min_width(200.0);
                            let search_id = ui.id().with("guide_base_search");
                            let mut q = ui.data_mut(|d| d.get_temp::<String>(search_id).unwrap_or_default());
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut q)
                                    .hint_text("Search base...")
                                    .desired_width(190.0),
                            );
                            if q.is_empty() {
                                resp.request_focus();
                            }
                            ui.separator();
                            ui.data_mut(|d| d.insert_temp(search_id, q.clone()));
                            let ql = q.trim().to_ascii_lowercase();
                            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                                for name in trade_base_options
                                    .iter()
                                    .filter(|n| ql.is_empty() || n.to_ascii_lowercase().contains(&ql))
                                {
                                    let sel = st.guide_trade_base.as_deref() == Some(name.as_str()) || (st.guide_trade_base.is_none() && trade_base.as_deref() == Some(name.as_str()));
                                    if ui.selectable_label(sel, name).clicked() {
                                        st.guide_trade_base = Some(name.clone());
                                        ui.memory_mut(|mem| mem.close_popup());
                                    }
                                }
                            });
                        });
                    }
                },
                |ui| {
                    if !guide.is_builtin {
                        if danger_button(ui, "Delete", c_err).clicked() {
                            do_delete = true;
                        }
                        if neutral_button(ui, "Edit", c_txt).clicked() {
                            do_edit = true;
                        }
                    } else if neutral_button(ui, "Duplicate", c_ter)
                        .on_hover_text("Copy into a custom guide you can freely edit")
                        .clicked()
                    {
                        do_copy = true;
                    }
                    if done > 0
                        && neutral_button(ui, "Reset", c_warn)
                            .on_hover_text("Clear checked steps for this guide")
                            .clicked()
                    {
                        do_reset = true;
                    }
                    if badge_button(ui, "Buy Base", if can_buy_base { c_pri } else { c_muted }, can_buy_base)
                        .on_hover_text("Open PoE trade search for this guide's base")
                        .clicked()
                    {
                        do_buy_base = true;
                    }
                    let roi_tip = {
                        let mods = guide.roi_trade_mods();
                        if mods.is_empty() { "No desired-output mods found for ROI".to_string() }
                        else {
                            let names: Vec<String> = mods.iter().take(6).map(|m| crate::trade::human_mod_text(&m.label, &m.regex)).collect();
                            format!("ROI (desired output mods): {}", names.join(" | "))
                        }
                    };
                    if badge_button(ui, "ROI", if can_roi { rgb_to_c32(t.secondary) } else { c_muted }, can_roi)
                        .on_hover_text(roi_tip)
                        .clicked()
                    {
                        do_roi = true;
                    }
                    if is_auto
                        && primary_button(ui, "▶ Automate", c_pri)
                            .on_hover_text(
                                "Run this guide end-to-end (point inventory item(s), auto-roll with Shift-click, merge, & verify manual steps)",
                            )
                            .clicked()
                    {
                        do_automate = true;
                    }
                },
            );

            if do_back {
                st.active_guide_id = None;
                st.guide_trade_base = None;
            } else if do_automate {
                st.workflow_setup_guide_id = Some(guide.id.clone());
            } else if do_buy_base {
                if let Some(ref base_name) = trade_base {
                    let ilvl = trade_spec.as_ref().and_then(|s| s.ilvl);
                    let url = crate::trade::buy_base_trade_url(&trade_league, base_name, ilvl);
                    match crate::trade::open_url(&url) {
                        Ok(()) => {
                            st.status_msg = format!("Opened PoE Trade for {} ({})", base_name, trade_league);
                            st.status_tone = UiTone::Secondary;
                        }
                        Err(e) => {
                            st.status_msg = e;
                            st.status_tone = UiTone::Error;
                        }
                    }
                } else {
                    st.status_msg = "No specific base name found for this guide (open in Builder and pick a base)".into();
                    st.status_tone = UiTone::Warning;
                }
            } else if do_roi {
                if let Some(ref base_name) = trade_base {
                    let roi_mods: Vec<crate::trade::RoiModQuery> = guide
                        .roi_trade_mods()
                        .into_iter()
                        .map(|m| crate::trade::RoiModQuery { label: m.label, regex: m.regex })
                        .collect();
                    let ilvl = trade_spec.as_ref().and_then(|s| s.ilvl);
                    if roi_mods.is_empty() {
                        st.status_msg = format!("No desired-output mods found for ROI (guide: {})", guide.title);
                        st.status_tone = UiTone::Warning;
                    } else {
                        let stats_path = crate::trade::default_trade_stats_file();
                        let mut idx = crate::trade::TradeStatsIndex::load_from_file(&stats_path);
                        let mut sync_err: Option<String> = None;
                        if idx.is_none() {
                            st.status_msg = "Fetching PoE trade stats for mod mapping...".into();
                            st.status_tone = UiTone::Muted;
                            match crate::trade::sync_trade_stats_to_file(&stats_path) {
                                Ok(_) => { idx = crate::trade::TradeStatsIndex::load_from_file(&stats_path); }
                                Err(e) => { sync_err = Some(e); }
                            }
                        }
                        let build = crate::trade::build_roi_trade_url_from_mods(
                            &trade_league,
                            Some(base_name.as_str()),
                            ilvl,
                            &roi_mods,
                            |label, regex| idx.as_ref().and_then(|i| i.resolve(label, regex)),
                        );
                        match crate::trade::open_url(&build.url) {
                            Ok(()) => {
                                let mapped = build.mapped_mods.len();
                                let unmapped = build.unmapped_mods.len();
                                let wanted_names: Vec<String> = roi_mods.iter().take(5).map(|m| crate::trade::human_mod_text(&m.label, &m.regex)).collect();
                                if let Some(e) = sync_err {
                                    st.status_msg = format!("Trade stats sync failed ({}). Opened base search for {} — mods not mapped. Wanted: {}", e, base_name, wanted_names.join(" | "));
                                    st.status_tone = UiTone::Warning;
                                } else if mapped == 0 {
                                    st.status_msg = format!("Opened trade for {} (0/{} mods mapped). Wanted: {}", base_name, roi_mods.len(), wanted_names.join(" | "));
                                    st.status_tone = UiTone::Warning;
                                } else {
                                    st.status_msg = format!("Opened ROI for {} ({} / {} desired mods mapped): {}", base_name, mapped, roi_mods.len(), wanted_names.join(" | "));
                                    st.status_tone = if unmapped == 0 { UiTone::Secondary } else { UiTone::Warning };
                                }
                            }
                            Err(e) => { st.status_msg = e; st.status_tone = UiTone::Error; }
                        }
                    }
                } else {
                    st.status_msg = "Pick a base first (use the base dropdown)".into();
                    st.status_tone = UiTone::Warning;
                }
            } else if do_reset {
                st.guides_store.reset_guide(&guide.id);
                let _ = save_guides_store(&st.guides_store, &st.guides_path);
            } else if do_edit {
                st.guide_editor = Some(GuideEditorState::from_guide(&guide, false));
            } else if do_copy {
                st.guide_editor = Some(GuideEditorState::from_guide(&guide, true));
            } else if do_delete {
                st.guides_store.delete_custom_guide(&guide.id);
                let _ = save_guides_store(&st.guides_store, &st.guides_path);
                st.active_guide_id = None;
            }
            return;
        } else {
            st.active_guide_id = None;
        }
    }

    // List mode toolbar: Search + "+ New Guide" on Row 1, Category filter pills on Row 2
    let mut open_new = false;
    split_row(
        ui,
        24.0,
        104.0,
        |ui| {
            ui.label(RichText::new("Find:").color(c_muted).size(11.5));
            let w = (ui.available_width() - 28.0).max(80.0);
            ui.add_sized(
                [w, 22.0],
                egui::TextEdit::singleline(&mut st.guide_search)
                    .hint_text("Search guides, mods, bases, ilvl..."),
            );
            if !st.guide_search.is_empty()
                && neutral_button(ui, "×", c_muted)
                    .on_hover_text("Clear search")
                    .clicked()
            {
                st.guide_search.clear();
            }
        },
        |ui| {
            if badge_button(ui, "+ New Guide", c_pri, true)
                .on_hover_text("Create a custom step-by-step crafting guide")
                .clicked()
            {
                open_new = true;
            }
        },
    );
    if open_new {
        st.guide_editor = Some(GuideEditorState::new_blank());
    }

    ui.add_space(4.0);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        for &cat_opt in GuideCategory::FILTER_ALL {
            let active = st.guide_category == cat_opt;
            let (lbl, col) = match cat_opt {
                None => ("All", if active { c_pri } else { c_muted }),
                Some(c) => (
                    c.label(),
                    if active {
                        category_color(c, t)
                    } else {
                        c_muted
                    },
                ),
            };
            if badge_button(ui, lbl, col, active).clicked() {
                st.guide_category = cat_opt;
            }
        }
    });
}

/// Renders the scrollable Guides body inside `CentralPanel`.
pub fn draw_guides_body(app: &mut PoeCraftApp, ui: &mut egui::Ui) -> GuidesDeferredActions {
    let mut actions = GuidesDeferredActions::default();

    let mode = {
        let st = app.state.lock().unwrap();
        if st.guide_editor.is_some() {
            2u8
        } else if st.active_guide_id.is_some() {
            1u8
        } else {
            0u8
        }
    };

    match mode {
        2 => draw_guide_editor(app, ui),
        1 => draw_guide_detail(app, ui, &mut actions),
        _ => draw_guide_list(app, ui),
    }

    actions
}

fn draw_guide_list(app: &mut PoeCraftApp, ui: &mut egui::Ui) {
    let t = app.theme;
    let c_card = rgb_to_c32(t.surface_edit);
    let c_hover = Color32::from_rgb(28, 32, 40);
    let c_border = rgb_to_c32(t.border);
    let c_border_hi = rgb_to_c32(t.border_hi);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_warn = rgb_to_c32(t.warning);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);
    let err_hover_bg = Color32::from_rgba_unmultiplied(c_err.r(), c_err.g(), c_err.b(), 36);

    let (guides, query, cat_filter, progress_map) = {
        let st = app.state.lock().unwrap();
        let all = st.guides_store.all_guides();
        let prog: Vec<(String, usize, usize)> = all
            .iter()
            .map(|g| {
                (
                    g.id.clone(),
                    st.guides_store.completed_count(g),
                    g.steps.len(),
                )
            })
            .collect();
        (all, st.guide_search.clone(), st.guide_category, prog)
    };

    let filtered: Vec<&CraftingGuide> = guides
        .iter()
        .filter(|g| {
            let cat_ok = match cat_filter {
                None => true,
                Some(GuideCategory::Custom) => !g.is_builtin || g.category == GuideCategory::Custom,
                Some(c) => g.category == c,
            };
            cat_ok && g.matches_query(&query)
        })
        .collect();

    let mut open_id: Option<String> = None;
    let mut edit_guide: Option<CraftingGuide> = None;
    let mut delete_id: Option<String> = None;
    let mut open_new = false;

    egui::ScrollArea::vertical()
        .id_salt("guides_list_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if filtered.is_empty() {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("No matching crafting guides")
                            .color(c_muted)
                            .size(13.0)
                            .strong(),
                    );
                    ui.add_space(6.0);
                    if primary_button(ui, "+ Create Custom Guide", c_pri).clicked() {
                        open_new = true;
                    }
                });
                return;
            }

            for guide in &filtered {
                let (done, total) = progress_map
                    .iter()
                    .find(|(id, _, _)| id == &guide.id)
                    .map(|(_, d, tot)| (*d, *tot))
                    .unwrap_or((0, guide.steps.len()));
                let is_done = total > 0 && done >= total;
                let cat_col = category_color(guide.category, t);

                let row_id = ui.make_persistent_id(("guide_card", &guide.id));
                let was_hovered = ui
                    .ctx()
                    .data(|d| d.get_temp::<bool>(row_id))
                    .unwrap_or(false);

                let frame_bg = if was_hovered { c_hover } else { c_card };
                let frame_stroke = if is_done {
                    Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(c_sec.r(), c_sec.g(), c_sec.b(), 110),
                    )
                } else if was_hovered {
                    Stroke::new(1.0, c_border_hi)
                } else {
                    Stroke::new(1.0, c_border)
                };

                let card_resp = egui::Frame::NONE
                    .fill(frame_bg)
                    .stroke(frame_stroke)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin {
                        left: 12,
                        right: 9,
                        top: 7,
                        bottom: 7,
                    })
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let right_w = if guide.is_builtin { 148.0 } else { 202.0 };
                        split_row(
                            ui,
                            22.0,
                            right_w,
                            |ui| {
                                micro_pill(ui, guide.category.label(), cat_col, true);
                                if !guide.is_builtin {
                                    micro_pill(ui, "USER", c_pri, false);
                                }
                                let title_btn = ui.add(
                                    egui::Button::new(
                                        RichText::new(&guide.title)
                                            .color(c_txt)
                                            .size(12.5)
                                            .strong(),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE)
                                    .truncate(),
                                );
                                if title_btn.clicked() {
                                    open_id = Some(guide.id.clone());
                                }
                            },
                            |ui| {
                                if !guide.is_builtin {
                                    if ghost_button(ui, "×", c_muted, c_err, err_hover_bg)
                                        .on_hover_text("Delete custom guide")
                                        .clicked()
                                    {
                                        delete_id = Some(guide.id.clone());
                                    }
                                    if neutral_button(ui, "Edit", c_txt).clicked() {
                                        edit_guide = Some((*guide).clone());
                                    }
                                }
                                let prog_txt = if is_done {
                                    format!("✓ {done}/{total}")
                                } else {
                                    format!("{done}/{total} steps")
                                };
                                let prog_col = if is_done {
                                    c_sec
                                } else if done > 0 {
                                    c_pri
                                } else {
                                    c_muted
                                };
                                micro_pill(ui, &prog_txt, prog_col, done > 0);
                            },
                        );

                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(&guide.summary).color(c_muted).size(11.5),
                            )
                            .truncate(),
                        );

                        if !guide.estimated_cost.is_empty() {
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                                micro_pill(
                                    ui,
                                    &format!("Cost: {}", guide.estimated_cost),
                                    c_warn,
                                    false,
                                );
                            });
                        }

                        if !guide.base_info.is_empty() {
                            ui.add_space(1.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("Base: {}", guide.base_info))
                                        .color(Color32::from_rgb(154, 165, 180))
                                        .size(10.5),
                                )
                                .truncate(),
                            );
                        }
                    });

                let rect = card_resp.response.rect;
                let hovered = ui.rect_contains_pointer(rect);
                ui.ctx().data_mut(|d| d.insert_temp(row_id, hovered));

                // Click anywhere on the card body (except right-side buttons) to open
                let body_click = ui.interact(
                    egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x - 10.0, rect.max.y)),
                    row_id.with("click"),
                    egui::Sense::click(),
                );
                if body_click.clicked() && edit_guide.is_none() && delete_id.is_none() {
                    open_id = Some(guide.id.clone());
                }

                let accent = if is_done {
                    c_sec
                } else if done > 0 {
                    c_pri
                } else {
                    cat_col
                };
                paint_left_accent(ui, rect, accent);
                ui.add_space(5.0);
            }
        });

    if open_new {
        app.state.lock().unwrap().guide_editor = Some(GuideEditorState::new_blank());
    } else if let Some(id) = delete_id {
        let mut st = app.state.lock().unwrap();
        st.guides_store.delete_custom_guide(&id);
        let _ = save_guides_store(&st.guides_store, &st.guides_path);
    } else if let Some(g) = edit_guide {
        app.state.lock().unwrap().guide_editor = Some(GuideEditorState::from_guide(&g, false));
    } else if let Some(id) = open_id {
        let mut st = app.state.lock().unwrap();
        st.active_guide_id = Some(id);
        st.guide_trade_base = None;
        st.status_msg.clear();
    }
}

fn draw_guide_detail(
    app: &mut PoeCraftApp,
    ui: &mut egui::Ui,
    actions: &mut GuidesDeferredActions,
) {
    let t = app.theme;
    let c_card = rgb_to_c32(t.surface_edit);
    let c_well = rgb_to_c32(t.extreme_bg);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_sec = rgb_to_c32(t.secondary);
    let c_ter = rgb_to_c32(t.tertiary);
    let c_warn = rgb_to_c32(t.warning);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);

    let (guide_opt, done_flags) = {
        let st = app.state.lock().unwrap();
        let active_id = st.active_guide_id.clone().unwrap_or_default();
        let g = st
            .guides_store
            .all_guides()
            .into_iter()
            .find(|g| g.id == active_id);
        let flags: Vec<bool> = match &g {
            Some(guide) => (0..guide.steps.len())
                .map(|i| st.guides_store.is_step_done(&guide.id, i))
                .collect(),
            None => Vec::new(),
        };
        (g, flags)
    };

    let Some(guide) = guide_opt else {
        app.state.lock().unwrap().active_guide_id = None;
        return;
    };

    let done_count = done_flags.iter().filter(|&&b| b).count();
    let total = guide.steps.len();
    let frac = if total > 0 {
        done_count as f32 / total as f32
    } else {
        0.0
    };
    let all_done = total > 0 && done_count >= total;

    let mut toggle_step: Option<usize> = None;

    egui::ScrollArea::vertical()
        .id_salt(("guide_detail_scroll", &guide.id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let (status_msg, status_is_err) = {
                let st = app.state.lock().unwrap();
                let is_err = matches!(st.status_tone, crate::gui::UiTone::Error | crate::gui::UiTone::Warning);
                (st.status_msg.clone(), is_err)
            };
            if !status_msg.is_empty() && status_msg != "Ready" && !status_msg.starts_with("Ready (") {
                let col = if status_is_err { c_warn } else { c_sec };
                ui.label(RichText::new(&status_msg).color(col).size(11.0));
                ui.add_space(4.0);
            }
            // Overview banner card
            let hdr_resp = egui::Frame::NONE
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
                    ui.add(
                        egui::Label::new(RichText::new(&guide.summary).color(c_txt).size(12.0))
                            .wrap(),
                    );
                    if !guide.base_info.is_empty() || !guide.estimated_cost.is_empty() {
                        ui.add_space(5.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                            if !guide.base_info.is_empty() {
                                micro_pill(ui, &format!("Base: {}", guide.base_info), c_ter, false);
                            }
                            if !guide.estimated_cost.is_empty() {
                                micro_pill(
                                    ui,
                                    &format!("Cost: {}", guide.estimated_cost),
                                    c_warn,
                                    false,
                                );
                            }
                        });
                    }

                    ui.add_space(6.0);
                    split_row(
                        ui,
                        16.0,
                        120.0,
                        |ui| {
                            let bar_w = ui.available_width().max(40.0);
                            let (bar_rect, _) = ui
                                .allocate_exact_size(egui::vec2(bar_w, 5.0), egui::Sense::hover());
                            ui.painter()
                                .rect_filled(bar_rect, CornerRadius::same(3), c_well);
                            if frac > 0.0 {
                                let fill = egui::Rect::from_min_size(
                                    bar_rect.min,
                                    egui::vec2(
                                        (bar_rect.width() * frac).max(4.0),
                                        bar_rect.height(),
                                    ),
                                );
                                ui.painter().rect_filled(
                                    fill,
                                    CornerRadius::same(3),
                                    if all_done { c_sec } else { c_pri },
                                );
                            }
                        },
                        |ui| {
                            ui.label(
                                RichText::new(if all_done {
                                    format!("✓ Complete ({done_count}/{total})")
                                } else {
                                    format!("{done_count} / {total} steps done")
                                })
                                .color(if all_done { c_sec } else { c_muted })
                                .size(11.0),
                            );
                        },
                    );
                });
            paint_left_accent(
                ui,
                hdr_resp.response.rect,
                if all_done { c_sec } else { c_pri },
            );

            ui.add_space(8.0);

            // Numbered step cards
            for (idx, step) in guide.steps.iter().enumerate() {
                let checked = done_flags.get(idx).copied().unwrap_or(false);
                let step_stroke = if checked {
                    Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(c_sec.r(), c_sec.g(), c_sec.b(), 90),
                    )
                } else {
                    Stroke::new(1.0, c_border)
                };
                let step_fill = if checked {
                    Color32::from_rgb(18, 24, 24)
                } else {
                    c_card
                };

                let step_resp = egui::Frame::NONE
                    .fill(step_fill)
                    .stroke(step_stroke)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin {
                        left: 12,
                        right: 10,
                        top: 7,
                        bottom: 8,
                    })
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());

                        // Header line: checkbox + step number/title + orb micro-pills
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                            let mut chk = checked;
                            if ui.checkbox(&mut chk, "").changed() {
                                toggle_step = Some(idx);
                            }
                            let num_col = if checked { c_sec } else { c_pri };
                            micro_pill(ui, &format!("STEP {}", idx + 1), num_col, true);

                            let mut title_rt = RichText::new(&step.title)
                                .color(if checked { c_muted } else { c_txt })
                                .size(12.5)
                                .strong();
                            if checked {
                                title_rt = title_rt.strikethrough();
                            }
                            ui.add(egui::Label::new(title_rt).wrap());

                            for orb in &step.orbs {
                                micro_pill(ui, orb, c_ter, false);
                            }
                            if let Some(ref auto) = step.automation {
                                let badge_col = match auto {
                                    WorkflowStepKind::ManualWait { .. } => c_warn,
                                    WorkflowStepKind::CombineItems { .. } => c_pri,
                                    _ => c_sec,
                                };
                                micro_pill(ui, &auto.badge_label(), badge_col, false);
                            }
                        });

                        if !step.detail.is_empty() {
                            ui.add_space(4.0);
                            let detail_col = if checked {
                                c_muted
                            } else {
                                Color32::from_rgb(206, 213, 224)
                            };
                            for (line_idx, raw) in step.detail.lines().enumerate() {
                                let line = raw.trim_end();
                                if line.trim().is_empty() {
                                    ui.add_space(3.0);
                                    continue;
                                }
                                let leading = line.chars().take_while(|c| *c == ' ').count();
                                let trimmed = line.trim_start();
                                let indent = ((leading as f32) / 2.0) * 28.0;
                                let is_header = trimmed.starts_with("Option ")
                                    || trimmed.starts_with("When ready:")
                                    || trimmed.starts_with("Before ")
                                    || (trimmed.ends_with(':') && indent == 0.0);
                                let mut text = RichText::new(trimmed)
                                    .color(detail_col)
                                    .size(if is_header { 11.5 } else { 11.0 });
                                if is_header && !checked {
                                    text = text.strong();
                                }
                                if indent > 0.0 {
                                    ui.scope(|ui| {
                                        ui.spacing_mut().indent = indent;
                                        ui.indent(egui::Id::new(("gstep", step.title.as_str(), line_idx)), |ui| {
                                            ui.add(egui::Label::new(text).wrap());
                                        });
                                    });
                                } else {
                                    ui.add(egui::Label::new(text).wrap());
                                }
                            }
                        }

                        if let Some(ref tip) = step.tip {
                            ui.add_space(5.0);
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(
                                    c_warn.r(),
                                    c_warn.g(),
                                    c_warn.b(),
                                    18,
                                ))
                                .stroke(Stroke::new(
                                    1.0,
                                    Color32::from_rgba_unmultiplied(
                                        c_warn.r(),
                                        c_warn.g(),
                                        c_warn.b(),
                                        70,
                                    ),
                                ))
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        ui.label(
                                            RichText::new("TIP").color(c_warn).size(10.0).strong(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(tip)
                                                    .color(Color32::from_rgb(232, 210, 170))
                                                    .size(11.0),
                                            )
                                            .wrap(),
                                        );
                                    });
                                });
                        }

                        if let Some(ref act) = step.action {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if badge_button(ui, act.button_label(), c_pri, true)
                                    .on_hover_text(
                                        "Send this crafting step straight into poe-craft",
                                    )
                                    .clicked()
                                {
                                    actions.step_action = Some(act.clone());
                                }
                            });
                        }
                    });

                if checked {
                    paint_left_accent(ui, step_resp.response.rect, c_sec);
                }
                ui.add_space(6.0);
            }
        });

    if let Some(idx) = toggle_step {
        let mut st = app.state.lock().unwrap();
        st.guides_store.toggle_step(&guide.id, idx);
        let _ = save_guides_store(&st.guides_store, &st.guides_path);
    }
}

fn draw_guide_editor(app: &mut PoeCraftApp, ui: &mut egui::Ui) {
    let t = app.theme;
    let c_card = rgb_to_c32(t.surface_edit);
    let c_border = rgb_to_c32(t.border);
    let c_pri = rgb_to_c32(t.primary);
    let c_err = rgb_to_c32(t.error);
    let c_muted = rgb_to_c32(t.muted);
    let c_txt = rgb_to_c32(t.text);

    let mut st = app.state.lock().unwrap();
    let mod_db = st.ensure_mod_db();
    let Some(ref mut ed) = st.guide_editor else {
        return;
    };

    let mut remove_step: Option<usize> = None;
    let mut move_up: Option<usize> = None;
    let mut move_down: Option<usize> = None;

    egui::ScrollArea::vertical()
        .id_salt("guide_editor_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Guide metadata card
            egui::Frame::NONE
                .fill(c_card)
                .stroke(Stroke::new(1.0, c_border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Title:").color(c_muted).size(11.5));
                        let tw = (ui.available_width() - 155.0).max(120.0);
                        ui.add_sized(
                            [tw, 22.0],
                            egui::TextEdit::singleline(&mut ed.title)
                                .hint_text("e.g. RF Helmet (Elder + Essence)"),
                        );
                        egui::ComboBox::from_id_salt("guide_ed_cat")
                            .width(96.0)
                            .selected_text(ed.category.long_label())
                            .show_ui(ui, |ui| {
                                for &c in GuideCategory::EDITABLE {
                                    ui.selectable_value(&mut ed.category, c, c.long_label());
                                }
                            });
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Base:").color(c_muted).size(11.5));
                        let bw = (ui.available_width() - 180.0).max(100.0);
                        ui.add_sized(
                            [bw, 22.0],
                            egui::TextEdit::singleline(&mut ed.base_info)
                                .hint_text("ilvl 84+ Royal Burgonet · Elder"),
                        );
                        ui.label(RichText::new("Cost:").color(c_muted).size(11.5));
                        let cw = ui.available_width().max(70.0);
                        ui.add_sized(
                            [cw, 22.0],
                            egui::TextEdit::singleline(&mut ed.estimated_cost).hint_text("~5 Div"),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Summary:").color(c_muted).size(11.5));
                        let sw = ui.available_width().max(120.0);
                        ui.add_sized(
                            [sw, 22.0],
                            egui::TextEdit::singleline(&mut ed.summary)
                                .hint_text("Short 1-line summary of the craft goal"),
                        );
                    });
                });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("ROI MODS (desired output for trade)")
                        .color(c_muted)
                        .size(10.5)
                        .strong(),
                );
                ui.label(
                    RichText::new("— used by ROI; if empty, falls back to guide outcome/builder mods")
                        .color(c_muted)
                        .size(10.0),
                );
            });
            ui.add_space(4.0);

            let mut remove_roi: Option<usize> = None;
            let mut import_roi_from_steps = false;
            let mut clear_roi = false;
            let mut add_roi_from_db: Option<(String, String)> = None;
            egui::Frame::NONE
                .fill(c_card)
                .stroke(Stroke::new(1.0, c_border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());

                    ui.label(
                        RichText::new("Pick from mod DB")
                            .color(c_muted)
                            .size(10.5)
                            .strong(),
                    );
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Search:").color(c_muted).size(11.0));
                        let sw = ui.available_width().max(120.0);
                        ui.add_sized(
                            [sw, 22.0],
                            egui::TextEdit::singleline(&mut ed.roi_mod_search)
                                .hint_text("e.g. tailwind, life, #elevated, spell suppression"),
                        );
                    });

                    let search_q = ed.roi_mod_search.trim().to_string();
                    if !search_q.is_empty() {
                        if mod_db.mods.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Mod DB not loaded (no mods available).")
                                    .color(c_muted)
                                    .size(10.5),
                            );
                        } else {
                            let hits = mod_db.search(&crate::mod_db::ModQuery {
                                group: "All".to_string(),
                                profile_id: None,
                                ilvl: None,
                                kind_filter: None,
                                active_influences: Vec::new(),
                                text: search_q.clone(),
                                include_blocked: false,
                            });
                            ui.add_space(4.0);
                            if hits.is_empty() {
                                ui.label(
                                    RichText::new("No matching mods.")
                                        .color(c_muted)
                                        .size(10.5),
                                );
                            } else {
                                ui.label(
                                    RichText::new(format!(
                                        "Matches ({} shown): click to add as ROI mod",
                                        hits.len().min(12)
                                    ))
                                    .color(c_muted)
                                    .size(10.0),
                                );
                                ui.add_space(2.0);
                                for hit in hits.iter().take(12) {
                                    let Some(entry) = mod_db.mods.get(hit.entry_idx) else {
                                        continue;
                                    };
                                    let key = if !entry.regex.trim().is_empty() {
                                        entry.regex.trim().to_ascii_lowercase()
                                    } else {
                                        entry.label.trim().to_ascii_lowercase()
                                    };
                                    let already = ed.roi_mods.iter().any(|m: &RoiModSpec| {
                                        let k = if !m.regex.trim().is_empty() {
                                            m.regex.trim().to_ascii_lowercase()
                                        } else {
                                            m.label.trim().to_ascii_lowercase()
                                        };
                                        !k.is_empty() && k == key
                                    });
                                    ui.horizontal(|ui| {
                                        let btn_label = if already { "Added" } else { "Add" };
                                        let btn_color = if already { c_muted } else { c_pri };
                                        if badge_button(ui, btn_label, btn_color, !already).clicked() && !already {
                                            add_roi_from_db = Some((entry.label.clone(), entry.regex.clone()));
                                        }
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&entry.label)
                                                    .color(if already { c_muted } else { c_txt })
                                                    .size(11.0),
                                            )
                                            .truncate(),
                                        );
                                        micro_pill(ui, &entry.kind, c_muted, false);
                                        micro_pill(ui, &entry.source, c_muted, false);
                                    });
                                }
                            }
                        }
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    if ed.roi_mods.is_empty() {
                        ui.label(
                            RichText::new("No ROI mods set. ROI will fall back to step/builder mods.")
                                .color(c_muted)
                                .size(11.0),
                        );
                        ui.add_space(4.0);
                    }
                    let roi_len = ed.roi_mods.len();
                    for (ridx, rm) in ed.roi_mods.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("#{}", ridx + 1)).color(c_muted).size(10.5));
                            let lw = ((ui.available_width() - 70.0) * 0.38).max(90.0);
                            ui.add_sized(
                                [lw, 20.0],
                                egui::TextEdit::singleline(&mut rm.label)
                                    .hint_text("Label (e.g. Tailwind)"),
                            );
                            let rw = (ui.available_width() - 40.0).max(120.0);
                            ui.add_sized(
                                [rw, 20.0],
                                egui::TextEdit::singleline(&mut rm.regex)
                                    .hint_text("Regex / match text (preferred)"),
                            );
                            if danger_button(ui, "×", c_err).clicked() {
                                remove_roi = Some(ridx);
                            }
                        });
                        if ridx + 1 < roi_len {
                            ui.add_space(2.0);
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if neutral_button(ui, "+ Add ROI mod", c_txt).clicked() {
                            ed.roi_mods.push(RoiModSpec::default());
                        }
                        if neutral_button(ui, "Import from steps", c_pri)
                            .on_hover_text("Pull desired mods from builder/verify steps (deduped)")
                            .clicked()
                        {
                            import_roi_from_steps = true;
                        }
                        if !ed.roi_mods.is_empty() && neutral_button(ui, "Clear", c_muted).clicked() {
                            clear_roi = true;
                        }
                    });
                });

            if let Some((label, regex)) = add_roi_from_db {
                let key = if !regex.trim().is_empty() {
                    regex.trim().to_ascii_lowercase()
                } else {
                    label.trim().to_ascii_lowercase()
                };
                let dup = ed.roi_mods.iter().any(|m: &RoiModSpec| {
                    let k = if !m.regex.trim().is_empty() {
                        m.regex.trim().to_ascii_lowercase()
                    } else {
                        m.label.trim().to_ascii_lowercase()
                    };
                    !k.is_empty() && k == key
                });
                if !dup {
                    ed.roi_mods.push(RoiModSpec { label, regex });
                }
            }
            if let Some(i) = remove_roi {
                if i < ed.roi_mods.len() {
                    ed.roi_mods.remove(i);
                }
            }
            if clear_roi {
                ed.roi_mods.clear();
            }
            if import_roi_from_steps {
                fn push_roi_mod(out: &mut Vec<RoiModSpec>, label: &str, regex: &str) {
                    let label = label.trim();
                    let regex = regex.trim();
                    if label.is_empty() && regex.is_empty() {
                        return;
                    }
                    let key = if !regex.is_empty() {
                        regex.to_ascii_lowercase()
                    } else {
                        label.to_ascii_lowercase()
                    };
                    let dup = out.iter().any(|m: &RoiModSpec| {
                        let k = if !m.regex.is_empty() {
                            m.regex.to_ascii_lowercase()
                        } else {
                            m.label.to_ascii_lowercase()
                        };
                        k == key
                    });
                    if !dup {
                        out.push(RoiModSpec {
                            label: label.to_string(),
                            regex: regex.to_string(),
                        });
                    }
                }

                let mut merged = ed.roi_mods.clone();
                // Normalize/dedupe existing first.
                let mut normalized: Vec<RoiModSpec> = Vec::new();
                for m in &merged {
                    push_roi_mod(&mut normalized, &m.label, &m.regex);
                }
                merged = normalized;

                for step in &ed.steps {
                    if let Some(GuideStepAction::OpenBuilder { spec, .. }) = &step.preserved_action {
                        for m in &spec.mods {
                            if m.role == ModRole::Want {
                                push_roi_mod(&mut merged, &m.label, &m.regex);
                            }
                        }
                    }
                    if let Some(auto) = step.effective_automation() {
                        match auto {
                            WorkflowStepKind::ManualWait { verify: Some(v), .. } => {
                                for c in &v.required_mods {
                                    push_roi_mod(&mut merged, &c.label, &c.regex);
                                }
                            }
                            WorkflowStepKind::CombineItems {
                                donor_verify,
                                target_verify,
                                post_verify,
                                ..
                            } => {
                                for v in [donor_verify, target_verify, post_verify]
                                    .into_iter()
                                    .flatten()
                                {
                                    for c in &v.required_mods {
                                        push_roi_mod(&mut merged, &c.label, &c.regex);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ed.roi_mods = merged;
            }

            ui.add_space(8.0);
            ui.label(
                RichText::new("CRAFTING STEPS")
                    .color(c_muted)
                    .size(10.5)
                    .strong(),
            );
            ui.add_space(4.0);

            let total_steps = ed.steps.len();
            for (idx, step) in ed.steps.iter_mut().enumerate() {
                egui::Frame::NONE
                    .fill(c_card)
                    .stroke(Stroke::new(1.0, c_border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        split_row(
                            ui,
                            22.0,
                            116.0,
                            |ui| {
                                micro_pill(ui, &format!("STEP {}", idx + 1), c_pri, true);
                                let tw = ui.available_width().max(100.0);
                                ui.add_sized(
                                    [tw, 22.0],
                                    egui::TextEdit::singleline(&mut step.title)
                                        .hint_text("Step title..."),
                                );
                            },
                            |ui| {
                                if total_steps > 1 && danger_button(ui, "×", c_err).clicked() {
                                    remove_step = Some(idx);
                                }
                                if idx + 1 < total_steps
                                    && neutral_button(ui, "↓", c_muted).clicked()
                                {
                                    move_down = Some(idx);
                                }
                                if idx > 0 && neutral_button(ui, "↑", c_muted).clicked() {
                                    move_up = Some(idx);
                                }
                            },
                        );

                        ui.add_space(4.0);
                        ui.add_sized(
                            [ui.available_width(), 44.0],
                            egui::TextEdit::multiline(&mut step.detail).hint_text(
                                "Step-by-step instructions (bench crafts, metamods, orbs)...",
                            ),
                        );

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Tip:").color(c_muted).size(11.0));
                            let tw = (ui.available_width() - 165.0).max(90.0);
                            ui.add_sized(
                                [tw, 20.0],
                                egui::TextEdit::singleline(&mut step.tip)
                                    .hint_text("Optional warning or cost-saving tip"),
                            );
                            ui.label(RichText::new("Tags:").color(c_muted).size(11.0));
                            let ow = ui.available_width().max(60.0);
                            ui.add_sized(
                                [ow, 20.0],
                                egui::TextEdit::singleline(&mut step.orbs_csv)
                                    .hint_text("Alt, Aug, Bench"),
                            );
                        });

                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Auto:").color(c_muted).size(11.0));
                            egui::ComboBox::from_id_salt(("guide_ed_auto", idx))
                                .width(142.0)
                                .selected_text(step.auto_mode.label())
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut step.auto_mode,
                                        EditorAutoMode::None,
                                        EditorAutoMode::None.label(),
                                    );
                                    if step.preserved_automation.is_some() {
                                        ui.selectable_value(
                                            &mut step.auto_mode,
                                            EditorAutoMode::Preserved,
                                            EditorAutoMode::Preserved.label(),
                                        );
                                    }
                                    ui.selectable_value(
                                        &mut step.auto_mode,
                                        EditorAutoMode::ManualWait,
                                        EditorAutoMode::ManualWait.label(),
                                    );
                                    ui.selectable_value(
                                        &mut step.auto_mode,
                                        EditorAutoMode::EnsureInfluence,
                                        EditorAutoMode::EnsureInfluence.label(),
                                    );
                                    ui.selectable_value(
                                        &mut step.auto_mode,
                                        EditorAutoMode::CombineItems,
                                        EditorAutoMode::CombineItems.label(),
                                    );
                                    ui.selectable_value(
                                        &mut step.auto_mode,
                                        EditorAutoMode::RollQuick,
                                        EditorAutoMode::RollQuick.label(),
                                    );
                                });

                            if matches!(
                                step.auto_mode,
                                EditorAutoMode::ManualWait
                                    | EditorAutoMode::EnsureInfluence
                                    | EditorAutoMode::RollQuick
                            ) {
                                egui::ComboBox::from_id_salt(("guide_ed_slot", idx))
                                    .width(74.0)
                                    .selected_text(step.auto_slot.label())
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut step.auto_slot,
                                            ItemSlot::Target,
                                            "Target",
                                        );
                                        ui.selectable_value(
                                            &mut step.auto_slot,
                                            ItemSlot::Donor,
                                            "Donor",
                                        );
                                    });
                            }

                            match step.auto_mode {
                                EditorAutoMode::ManualWait => {
                                    egui::ComboBox::from_id_salt(("guide_ed_mk", idx))
                                        .width(92.0)
                                        .selected_text(step.auto_manual_kind.label())
                                        .show_ui(ui, |ui| {
                                            for &k in ManualStepKind::ALL {
                                                ui.selectable_value(
                                                    &mut step.auto_manual_kind,
                                                    k,
                                                    k.label(),
                                                );
                                            }
                                        });
                                    let rw = ui.available_width().max(80.0);
                                    ui.add_sized(
                                        [rw, 20.0],
                                        egui::TextEdit::singleline(&mut step.auto_verify_regex)
                                            .hint_text("Optional verify regex..."),
                                    );
                                }
                                EditorAutoMode::EnsureInfluence => {
                                    egui::ComboBox::from_id_salt(("guide_ed_inf", idx))
                                        .width(92.0)
                                        .selected_text(&step.auto_influence)
                                        .show_ui(ui, |ui| {
                                            for inf in ["hunter", "redeemer", "warlord", "crusader"]
                                            {
                                                ui.selectable_value(
                                                    &mut step.auto_influence,
                                                    inf.to_string(),
                                                    inf,
                                                );
                                            }
                                        });
                                }
                                EditorAutoMode::RollQuick => {
                                    ui.add_sized(
                                        [66.0, 20.0],
                                        egui::TextEdit::singleline(&mut step.auto_quick_orb)
                                            .hint_text("alt"),
                                    );
                                    let rw = ui.available_width().max(80.0);
                                    ui.add_sized(
                                        [rw, 20.0],
                                        egui::TextEdit::singleline(&mut step.auto_verify_regex)
                                            .hint_text("Target regex..."),
                                    );
                                }
                                _ => {}
                            }
                        });
                    });
                ui.add_space(5.0);
            }

            if neutral_button(ui, "+ Add Step", c_txt).clicked() {
                let n = ed.steps.len() + 1;
                ed.steps.push(GuideEditorStep {
                    title: format!("Step {n}"),
                    ..Default::default()
                });
            }
        });

    if let Some(i) = remove_step
        && ed.steps.len() > 1
    {
        ed.steps.remove(i);
    } else if let Some(i) = move_up
        && i > 0
    {
        ed.steps.swap(i - 1, i);
    } else if let Some(i) = move_down
        && i + 1 < ed.steps.len()
    {
        ed.steps.swap(i, i + 1);
    }
}
