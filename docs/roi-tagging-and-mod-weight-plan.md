# Implementation Plan: Guide ROI Tagging UI + Mod Tier/Weight View

Date: 2026-12-06  
Status: Planned (validated by codebase exploration)

## Validation Summary

### 1. Guide ROI tagging UI — Feasible (MVP)
- `CraftingGuide` already has explicit ROI data: `roi_mods: Vec<RoiModSpec>` with serde default/skip-empty (`src/guides.rs`).
- ROI already prefers explicit `roi_mods` (`CraftingGuide::roi_trade_mods()`), and Guides ROI uses it (`src/gui/guides_view.rs`).
- Trade query/mapping accepts label+regex (`src/trade.rs`).
- Main gap: Guides editor does not carry `roi_mods` through state/build, so edit/save currently wipes them.

### 2. Mod tier/weight view in Builder — Partial -> Feasible for MVP
- `assets/mod_db.json` / `src/mod_db.rs` already contain the needed data for MVP: per-tier `tier/name/ilvl/weight/values`, mod `spawn_weights`, `kind/domain/source/elevated`, profile tags + influence prefix.
- Builder already computes/shows eligible tiers, top tier, and resolved weight (`src/mod_db.rs::search`, `src/gui/builder_view.rs` tooltips/rows).
- Missing for full "blocked/conflict" accuracy: RePoE mod-group/family exclusivity is not stored in mod DB; some fossil/essence/metacraft/bench rules are out of scope.
- Current blocker for "show unavailable": `ModDb::search()` drops ineligible mods.

---

## (1) Guide ROI Tagging UI (MVP, fixes data-loss)

### Goal
Allow users to edit guide ROI desired-output mods in the Guides editor, and preserve ROI mods when editing/duplicating/saving custom guides.

### Files
- `src/gui/guides_view.rs` (primary)
- `src/guides.rs` (optional small normalization helper)

### Steps
1. **Plumb ROI mods through editor state**
   - Add `roi_mods: Vec<RoiModSpec>` to `GuideEditorState`.
   - `new_blank()`: `roi_mods: vec![]`.
   - `from_guide()`: clone `guide.roi_mods` (fixes wipe on Edit/Duplicate).
   - Import `RoiModSpec`.

2. **Save sanitized ROI mods**
   - In `build_guide()`, replace `roi_mods: Vec::new()` with sanitized editor ROI mods.
   - Sanitize:
     - trim `label` and `regex`
     - drop rows where both are empty
     - dedupe by key (`regex` if present else `label`, case-insensitive), consistent with `roi_trade_mods()`.

3. **Add ROI editor UI**
   - In `draw_guide_editor()`, add a "ROI Mods (desired output for trade)" section after metadata (before steps).
   - Per row: `Label` input, `Regex / match text` input, delete button.
   - Actions: `+ Add ROI mod`, `Import from steps`, optional `Clear`.
   - `Import from steps` sources (structured only):
     - `GuideStepAction::OpenBuilder.spec.mods` where role == Want
     - `WorkflowStepKind::ManualWait.verify.required_mods`
     - `WorkflowStepKind::CombineItems` donor/target/post verify `required_mods`
   - Hint: "ROI uses these mods first. If empty, ROI falls back to guide outcome/builder mods."

4. **Compatibility**
   - No migration required (`roi_mods` already serde default/skip-empty; `GuidesStore` round-trips full custom guides).
   - Built-in guides remain code-defined; Duplicate creates editable custom copy with ROI preserved.

### Verification
- `cargo check`
- Manual:
  - Duplicate built-in with ROI mods -> ROI rows visible/editable.
  - Save/reopen -> ROI mods persist in guides store.
  - Edit existing custom guide with ROI mods -> no wipe.
  - New custom guide without ROI mods -> fallback still works.
  - Import from steps populates/dedupes.

### Risks
- Bad manual regex/text: acceptable (trade mapping already reports unmapped mods).
- Main bug fixed by this work: ROI mod wipe on editor save.

---

## (2) Mod Tier/Weight View in Builder (MVP, no mod_db schema change)

### Goal
Show mod tier/weight/availability reasons in Builder for the selected base/profile, ilvl, and influences; optionally show blocked/unavailable mods.

### Files
- `src/mod_db.rs` (primary data/availability)
- `src/recipe_builder.rs` (Builder UI state/query)
- `src/gui/builder_view.rs` (rendering/controls)

### Steps
1. **Add availability-aware search (`src/mod_db.rs`)**
   - Extend `ModQuery` with `include_blocked: bool` (default false).
   - Extend `ModSearchHit` (or add row model) with:
     - `available: bool`
     - `blocked_reason: Option<...>` / display string
     - `resolved_weight: Option<u32>`
     - keep existing tier/weight/top-tier fields
   - Add assessment helper (profile + influences + ilvl + kind/domain):
     - domain match
     - influence active (`source != base` requires active influence)
     - spawn-weight tag resolution using active tags (`profile.tags` + `<influence_prefix><suffix>`)
     - ilvl eligibility (`any tier.ilvl <= ilvl`)
   - Refactor `search()`:
     - `include_blocked=false`: preserve current behavior.
     - `include_blocked=true`: include unavailable rows with reason and lower score (do not silently drop).

2. **Builder state (`src/recipe_builder.rs`)**
   - Add `show_blocked: bool` to `BuilderUi` (default false).
   - Pass `include_blocked` in `ensure_search()` query.
   - Keep existing invalidation behavior.

3. **Builder UI (`src/gui/builder_view.rs`)**
   - Add `Show blocked` toggle near mod search/kind filters.
   - Mod rows:
     - available: current style
     - blocked: dimmed, disabled add (or clearly marked), reason badge (`ilvl`, `influence`, `base`, `domain`)
     - show tier range/top tier, ilvl, resolved spawn weight
   - Tooltip: reason + full tier table; mark tiers below ilvl.
   - Bottom summary: when no profile selected show "weights/availability approximate"; show simple want affix count hint (`P x / S y`).

4. **Availability semantics (MVP)**
   - Included: influence inactive, base/profile spawn-tag mismatch or zero weight, domain mismatch, no tier <= selected ilvl.
   - Excluded (deferred): true mod-group/family conflicts, fossil/essence/metacraft/bench blocking, real in-item affix fullness beyond simple warning.
   - Future for real conflicts: persist RePoE `group` in `ModDbEntry` and regenerate `assets/mod_db.json`.

### Verification
- `cargo check`
- Manual:
  - Select profile/ilvl/influence -> rows show weights/tier ranges.
  - Toggle `Show blocked` -> unavailable mods appear with reasons.
  - Lower ilvl -> ilvl-blocked mods shown/marked.
  - Remove influence -> influence mods blocked.
  - Change profile/base family -> availability/weights update.
  - No-profile mode -> no false base-specific blocking claims.
  - Existing add/tier clamp/odds behavior unchanged.

### Risks
- UI clutter: keep blocked rows off by default.
- Search noise/perf: score blocked rows below available.
- Layout: reuse existing rows/tooltips (fixed 880x560 builder).
