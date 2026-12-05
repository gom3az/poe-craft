# Automation Navigation Plan

**Status:** design / approved direction  
**Scope:** safe automatic opening of the Crafting Bench and Horticrafting Station, starting from the normal stash workflow, with the inventory and stash panels open.  
**Goal:** remove the fixed-position world-click assumption without reintroducing the item-drop failure mode.

## Implementation status

- **Phase 0 (safety + layout parsing):** done.
- **Phase 1 (calibration data / nav profile):** done.
- **Phase 2 (stash-pose preflight + safe station click + verified bench flow):** done.
- **Phase 3 (UX/polish/docs):** done (this change): clearer calibration labels/help text, workflow pose/fallback messaging, README safety flow/limitations.
- **Phase 4 (bench → Harvest travel):** optional / not implemented.
- **Phase 5 (portal reset):** optional / not implemented.

Verification note: see the change report for the exact `cargo fmt`/`test`/`clippy`/`build --release` results.

---

## 1. Problem statement

The current bench/Harvest automation stores two raw world-space click points:

- `BenchPoints.station`
- `CoordProfile.harvest_station`

Those points were captured by eye from one camera position. If the character moves, the station shifts on screen and the click lands somewhere else. In the reported incident the sequence was:

1. Station click landed on an item in the inventory → pickup.
2. The next automatic click landed in the world → item dropped.

The bench panel points (`search`, `first_result`, `craft`, `close`) and the Harvest panel are screen-anchored and are not the problem. The problem is the **blind world click** and the **pickup → world-click** chain.

The normal starting state is:

- character standing at the stash;
- inventory open;
- stash open.

That is a known state and should be the default starting pose.

---

## 2. Hard constraints

Path of Exile exposes:

- no “interact with nearest object” key;
- no chat command that opens the Crafting Bench or Horticrafting Station;
- no supported API for world interaction.

The client only accepts a mouse click at a screen coordinate. Memory reading or injection is not acceptable.

Therefore:

- the station click itself cannot be avoided if the opening is automated;
- the design must make the coordinate **derived, probed, and non-destructive**, not guessed;
- the only zero-screen-position alternative is manual opening, which remains the fallback.

---

## 3. Decisions

1. **Stash is the default pose.** Most crafts start at the stash. No waypoint walk and no `/hideout` reset are required for the normal flow.
2. **Auto-close inventory/stash.** The app closes both panels using calibrated close buttons before navigating. Manual close remains available.
3. **Manual item placement.** The workflow never picks up an inventory item to place it in the bench. This breaks the pickup → drop chain.
4. **Clipboard probe before every station click.** Move to the target, press `Ctrl+C` without clicking. If it returns an item, abort.
5. **One station click per attempt.** No retries.
6. **No panel clicks until the bench item slot is verified.** Verification is a `Ctrl+C` copy of the calibrated bench item slot compared with the target item identity.
7. **Pose invalidation on failure.** If a station click does not lead to a verified panel, the next navigation step cannot auto-click.
8. **Window size and layout fingerprint guards.** Navigation refuses to run if the game window size or the hideout layout changed.
9. **Panel rectangles are secondary.** The primary safety comes from the clipboard probe, the manual placement gate, and item-slot verification.

---

## 4. Architecture overview

```
.hideout file
    │ parse
    ▼
HideoutLayout (world coordinates)
    │ calibrate per camera pose
    ▼
HideoutNav { poses, close points, window size, fingerprint }
    │
    ├── stash pose   (default start: at stash, panels open)
    ├── bench pose   (after bench interaction)
    └── harvest pose (after Harvest interaction)

Workflow
    │
    ├── pose picker (default: Stash)
    ├── auto-close inventory/stash
    ├── compute target from current pose
    ├── window/size/fingerprint checks
    ├── UI-rect guard (secondary)
    ├── clipboard probe at target
    ├── one world click
    ├── bench: manual item placement + item-slot verification
    ├── bench: search → result → confirm → craft → close
    └── harvest: manual wait
```

New module: `src/hideout.rs`.

---

## 5. Data model

### 5.1 Hideout layout

```rust
pub struct HideoutDoodad {
    pub hash: u64,
    pub x: i32,
    pub y: i32,
}

pub struct HideoutLayout {
    pub name: String,
    pub hash: u64,
    pub doodads: BTreeMap<String, HideoutDoodad>,
    pub fingerprint: String,
}
```

The user’s layout (`/home/test/myho.hideout`) contains:

| Doodad | World (x, y) |
|---|---|
| Waypoint | 246, 158 |
| Crafting Bench | 182, 183 |
| Horticrafting Station | 152, 110 |
| Stash | 170, 124 |
| Map Device | 136, 159 |

### 5.2 Affine transform

```rust
pub struct Affine2 {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}
```

World → window-relative screen:

```text
screen_x = a*x + b*y + tx
screen_y = c*x + d*y + ty
```

Solved by least squares from at least four captured doodads. Reject if RMS error is greater than ~3 px.

### 5.3 Pose

```rust
pub struct NavPose {
    pub transform: Affine2,
    pub rms: f64,
    pub direct: BTreeMap<String, Point>, // exact window-relative points captured at this pose
}
```

The runtime prefers `direct` points for the target station; the transform is used only when the target was not directly captured at that pose.

### 5.4 Navigation profile

```rust
pub struct HideoutNav {
    pub layout_path: String,
    pub hideout_name: String,
    pub hideout_hash: u64,
    pub doodads: BTreeMap<String, HideoutDoodad>,
    pub fingerprint: String,
    pub window_size: (u32, u32),
    pub poses: BTreeMap<String, NavPose>, // "stash", "bench", "harvest"
    pub inventory_close: Option<Point>,
    pub stash_close: Option<Point>,
    pub inventory_rect: Option<Rect>,
    pub harvest_panel_rect: Option<Rect>,
}
```

`CoordProfile` gains `nav: Option<HideoutNav>`.

`BenchPoints` gains `item_slot: Option<Point>`.

Because `Affine2` uses `f64`, `CoordProfile` must derive `PartialEq` only, not `Eq`.

All stored screen points are **window-relative**, so moving the game window does not break them.

---

## 6. Hideout file parsing

`src/hideout.rs`:

- strip the UTF-8 BOM;
- parse the new JSON-style `.hideout` format;
- use a small line-based parser so duplicate keys are not silently lost
  (the user’s file contains many duplicate `Primeval Bench` entries);
- extract `hideout_name`, `hideout_hash`, and the named doodads;
- required names: `Waypoint`, `Crafting Bench`, `Horticrafting Station`;
- if a required name is duplicated or missing, disable the corresponding navigation with a clear reason;
- ignore rotation `r` and variant `fv` for navigation; keep `hash`, `x`, `y`;
- fingerprint = stable hash of `hideout_hash` plus the target doodads’ `(name, hash, x, y)`;
- reloading a changed layout invalidates the calibration.

Fallback if parsing fails: manual opening only.

---

## 7. Calibration

### 7.1 Poses

Calibration starts at the **stash** (normal crafting start). Each pose is calibrated where you actually stand; movement between poses is manual. A pose only needs 4+ doodads that are **visible from that pose** — they do not have to be the same set for every pose, and they do not all need to be visible from stash.

**1. Stash pose (default, required, first)**

- Stand at the normal stash spot (inventory/stash may be open in normal play; panels can be closed during capture for visibility).
- Capture four visible doodads, for example: Stash, Map Device, Crafting Bench, Horticrafting Station.
- Hover the base of each doodad and press the capture key.
- Solve the transform; show RMS; run the hover test.
- Only targets that are visible and hover-test correctly from stash are auto-clickable from stash.

**2. Bench pose (second, required for bench → Harvest)**

- Manually move to the crafting bench (normal interaction). Wait until the camera/character is in the bench position.
- Capture four visible doodads from that position.
- Solve and hover-test the Harvest point from the bench pose.

**3. Harvest pose (third, optional)**

- Manually move to the horticrafting station position.
- Capture four visible doodads from that position.
- Useful for returning to the bench or for a Harvest-first start.

The pose tour does not perform any automated world clicks. It only records cursor positions. If a target is not visible from a selected pose, that is a normal manual fallback (not an error).

### 7.2 Hover test

After solving a pose, the app moves the cursor to the computed Crafting Bench / Horticrafting Station point **without clicking**. The user visually confirms the cursor is on the doodad. If not, recalibrate.

This is the main calibration validation and is completely safe.

### 7.3 Auto-close calibration

With the inventory and stash open:

- capture the inventory close button (`X`), or record that the `I` key should be used;
- capture the stash close button (`X`).

Store the two window-relative points.

Runtime order: inventory close first, then stash close. If the inventory has no `X`, send `I` instead. Prefer the close buttons to avoid key injection.

If either close point is not calibrated, the auto-close preflight is unavailable and the user must close the panels manually.

### 7.4 Bench panel calibration

Capture with the bench open and a test item in the slot:

1. item slot
2. search box
3. first result row
4. Craft button
5. Close button

`item_slot` is required for automated bench crafting. Old profiles without it fall back to manual bench crafting.

### 7.5 Inventory safe area

Optional but recommended: capture the top-left and bottom-right corners of the inventory panel background. Store the rectangle.

If absent, use a conservative fallback (right side of the window). The rectangle is a secondary guard, not the primary safety.

---

## 8. Runtime

### 8.1 Pose picker

At the first navigation step, show:

> Where are you?
> `[Stash]` `[Bench]` `[Harvest]` `[Manual]`
> Close all panels and stand still.

- Default: **Stash**.
- The options come from the calibrated poses.
- `Manual` disables auto-navigation for this step and hands over to the existing manual wait.
- If the target panel is already open, the user can choose the corresponding pose and the workflow skips the world click.

The pose picker is shown once per run, or again after a failure invalidates the pose.

### 8.2 Auto-close preflight

Starting state: inventory and stash open.

1. Click the calibrated inventory close point.
2. Click the calibrated stash close point.
3. Wait briefly.
4. Continue.

There is no world click in this preflight. The clicks are UI close buttons, not item slots.

If the panels are already closed, the user selects “Already closed” and the preflight is skipped.

If auto-close is unavailable or fails, the user closes the panels manually and confirms.

### 8.3 Target click pipeline

For each station opening:

1. Resolve the target point from the current pose:
   - direct captured point, if present;
   - otherwise apply the affine transform.
2. Convert to absolute screen coordinates using the current window origin.
3. Check the window size matches the calibration. If not → manual fallback.
4. Check the layout fingerprint. If changed → manual fallback.
5. Validate the point:
   - inside the game window with a margin;
   - outside the inventory rectangle;
   - outside the stash rectangle;
   - outside the bench panel rectangle;
   - outside the Harvest panel rectangle, if calibrated.
   If invalid → manual fallback with a reason.
6. **Clipboard probe:** move to the target and press `Ctrl+C` without clicking.
   - If an item is returned, the point is over an item slot or an item is on the cursor → abort, no click.
   - If nothing is returned, continue.
7. Move, hover, click **once**.
8. Wait 1.5–2.5 s. Do not click again.
9. Verify the panel:
   - bench: item-slot copy must match the target item;
   - harvest: the manual wait is the verification.

If verification fails, set the pose to unknown and hand over to the manual wait. Never retry the station click.

### 8.4 Bench flow

1. Copy the target item from its inventory slot (no click) to record its identity.
   - If this fails → manual fallback.
2. Pose picker if the current pose is unknown (default Stash).
3. Auto-close inventory/stash if the starting state says they are open.
4. If the current pose is `bench` and the target is the Crafting Bench, skip the world click.
5. Otherwise run the target click pipeline for the Crafting Bench.
6. Prompt:
   > Place the target item in the bench slot. If the bench did not open, open it manually first. Make sure no item is on your cursor. Then press F7.
7. Verify the calibrated `item_slot` via `Ctrl+C`.
   - The copied item must match the target’s name, base type, and rarity.
   - If it does not match → manual fallback, **no panel clicks**.
8. Click search, type the mod text, click the first result.
9. Re-verify the item slot immediately before the craft click.
10. Irreversible confirmation (existing setting).
11. Click Craft, then Close.
12. Copy the item from the inventory slot and run the existing `verify` spec.
13. On success, set the current pose to `bench`.

### 8.5 Harvest flow

1. Pose must be `bench` (normal) or `stash` (Harvest-first).
2. If the current pose is `harvest`, skip the world click.
3. Otherwise run the target click pipeline for the Horticrafting Station.
4. Hand over to the existing manual Harvest wait:
   > Choose your Harvest craft, then press F7.
5. On confirmation, verify the item and set the pose to `harvest`.

If the station click misses, the manual wait still lets the user open the station by hand. No retries, no second world click.

### 8.6 Fallback reasons

Every failure produces a specific reason in the existing manual wait prompt:

- “No hideout navigation pose selected — open the bench manually”
- “Computed bench click is inside the inventory — close panels or recalibrate”
- “Game window size changed — recalibrate navigation”
- “Hideout layout changed — reload the layout and recalibrate”
- “Bench panel not open or the target item is not in the slot”
- “Bench item slot is not calibrated — recalibrate the bench panel”
- “Could not read the target item from the inventory”
- “This input backend cannot type text”
- “Craft confirmation was declined”
- “Craft result did not match the expected modifier”

---

## 9. Safety invariants

1. One world click per station-open attempt.
2. No world click inside a known UI rectangle.
3. No world click if the clipboard probe returns an item.
4. No panel click until the bench item slot copy matches the target item.
5. No automatic item pickup followed by an automatic world click.
6. No station-click retry.
7. Pose becomes unknown after a failed station interaction.
8. Navigation refuses to run on window-size or layout-fingerprint mismatch.
9. Manual fallback is always available and always safe.

---

## 10. UI changes

### Calibrate screen (`src/gui/craft_view.rs`)

Replace the old bench station and raw Harvest station captures with:

- **Bench Panel** — 5-point capture: item slot → search → first result → Craft → Close.
- **Hideout Navigation**
  - layout path field + Load
  - layout name/hash and fingerprint status
  - `Calibrate Stash Pose`
  - `Calibrate Bench Pose`
  - `Calibrate Harvest Pose`
  - inventory close point
  - stash close point
  - inventory safe area
  - preview map of doodads
  - `Hover Test Bench`
  - `Hover Test Harvest`
  - RMS error display

### GUI wiring (`src/gui/mod.rs`)

- `start_calibrate_nav_pose(pose, doodads)`
- `start_calibrate_close_points()`
- `start_calibrate_inventory_rect()`
- persist the new nav data
- render the pose picker and the auto-close prompt
- show navigation fallback reasons in the workflow view

### Workflow view (`src/gui/workflow_view.rs`)

- show the current pose;
- show the last navigation decision and the reason for a fallback.

---

## 11. File-by-file changes

| File | Change |
|---|---|
| `src/hideout.rs` (new) | BOM-tolerant parser, duplicate handling, fingerprint, `Affine2` solve/apply, `NavPose`, `HideoutNav`, point resolution, click validation. |
| `src/config.rs` | `BenchPoints.item_slot`; `CoordProfile.nav`; serialization/load; preserve `nav` in `with_slots`; update the empty-profile filter; drop `Eq` from `CoordProfile`. |
| `src/workflow.rs` | `current_pose`; pose picker; auto-close preflight; `nav_click_doodad`; clipboard probe; safe-click guard; pre-copy identity; bench item-placement gate; item-slot verification; rewrite `run_bench_craft` and `run_harvest_open`; remove all `station`/`harvest_station` world clicks. |
| `src/hypr.rs` | `window_rect_from_json` helper for `at`/`size`. |
| `src/platform/x11.rs` | Include `at`/`size` in `window_info_json` via geometry and translate coordinates. |
| `src/platform/windows.rs` | Include `at`/`size` in the window JSON. |
| `src/gui/craft_view.rs` | New calibration sections, preview map, hover test. |
| `src/gui/mod.rs` | New calibration workers, pose picker wiring, auto-close prompt, config persistence. |
| `tests/integration.rs` | New click-recording tests; update bench/harvest tests for the new prompts and verification. |
| `README.md` | Navigation setup, stash workflow, auto-close, safety rules, limitations. |

---

## 12. Tests

### Parser and math

- BOM stripping.
- Duplicate doodad keys.
- Missing required doodads.
- Fingerprint stability.
- Synthetic affine + noise; RMS rejection.
- Direct-point preference.
- Window-relative conversion and window-size mismatch.

### Workflow

Use the existing `RecordingPlatform` plus a scripted clipboard that can return different text per cursor position.

- Safe point → exactly one world click, then panel sequence.
- Point inside inventory → zero clicks, manual fallback with reason.
- Clipboard probe returns an item → zero clicks, manual fallback.
- Clipboard probe returns nothing → one click.
- Bench item verification returns the wrong item → no search/result/craft clicks.
- Bench item verification returns the target → full sequence.
- `item_slot` missing → manual fallback, zero clicks.
- Window size mismatch → zero clicks.
- Layout fingerprint mismatch → zero clicks.
- Station click “misses” (panel verification fails) → no retry click, manual fallback.
- Pose `bench` + target `Crafting Bench` → no world click.
- Auto-close clicks inventory close then stash close, and performs no world click during the preflight.
- Auto-close unavailable → manual close prompt, no world click until confirmed.
- Harvest: safe click then manual wait; unsafe point → manual wait with reason.
- Assert no test can produce the sequence “inventory click → world click.”

---

## 13. Phases

### Phase 0 — Safety hotfix

- [ ] Remove `BenchPoints.station` and `CoordProfile.harvest_station` from the workflow click path.
- [ ] Add `BenchPoints.item_slot`.
- [ ] Bench flow: open the bench manually, place the item, verify the slot via `Ctrl+C`, then search/craft/close.
- [ ] Harvest stays manual.
- [ ] Update tests.

This removes the weapon-drop path immediately, before navigation exists.

### Phase 1 — Layout and calibration

- [ ] `src/hideout.rs` parser and affine math.
- [ ] `CoordProfile.nav`, `BenchPoints.item_slot`.
- [ ] Stash/bench/harvest pose calibration UI.
- [ ] Auto-close point calibration.
- [ ] Inventory safe area.
- [ ] Hover test and preview map.
- [ ] Parser/affine tests.

### Phase 2 — Runtime navigation

- [ ] Pose picker (default Stash).
- [ ] Auto-close preflight.
- [ ] Target click pipeline with clipboard probe and UI-rect guard.
- [ ] Bench flow with manual placement and item-slot verification.
- [ ] Harvest flow with navigation and manual wait.
- [ ] Pose invalidation and fallback reasons.
- [ ] Workflow click-sequence tests.

### Phase 3 — UX and polish

- [ ] Navigation preview map in the GUI.
- [ ] Dry-run/preview mode.
- [ ] Better fallback messages.
- [ ] README documentation.

### Phase 4 — Optional reset/travel helper

- [ ] Portal scroll → town → `/hideout`, or waypoint UI → town → `/hideout`.
- [ ] Default off.
- [ ] Used only when the character is not at a calibrated pose.

### Phase 5 — Optional vision

- [ ] Panel probes or minimap icon detection.
- [ ] Cross-platform screen capture.
- [ ] Only if true position independence or automatic panel-state detection is required.

---

## 14. Risks and limitations

- **Screen click is unavoidable** for automated station opening. The safety comes from the clipboard probe, manual placement gate, and verification, not from avoiding the click.
- **Zoom changes** break the world transform. A zoom change causes the station click to miss; panel verification catches it and falls back. A future “scroll to max zoom” normalization step can make this deterministic.
- **Window size/UI scale changes** are checked by window size; UI-scale changes are caught by item-slot verification failing.
- **Pose accuracy** depends on standing at approximately the calibrated interaction spot. The pose picker and hover test make this clear; a mismatch falls back safely.
- **Held item before the station click** is the remaining edge case. The clipboard probe at the target is the automated check; the start prompt also asks the user to confirm no item is on the cursor. The manual placement gate prevents a pickup from being followed by an automatic world click.
- **Auto-close click misses** are low-risk: the click is on a UI button, not an item slot. If the panel stays open, the target click is rejected by the UI-rect guard or fails verification, and the workflow falls back.
- **Cross-platform**: the core plan needs no screen capture. If panel probes are added later, Linux/XWayland can use `x11rb`; Windows needs GDI capture.

---

## 15. Sandbox test procedure

The built-in `guide_automation_sandbox` guide (“Automation Test: Bench Craft + Harvest Station”) is the acceptance test.

1. Put a Rare item with an open prefix in the calibrated Target inventory slot.
2. Stand at the stash with inventory and stash open.
3. Start the sandbox guide.
4. Pose picker: select **Stash** (default).
5. Auto-close: the app closes the inventory and stash.
6. Bench step:
   - app clicks the Crafting Bench once;
   - app asks you to place the item;
   - app verifies the bench slot;
   - app searches “maximum Life”, picks the first result;
   - app asks for confirmation (unless disabled);
   - app crafts, closes, and verifies the crafted modifier.
7. Harvest step:
   - app clicks the Horticrafting Station from the bench pose;
   - app waits for you to choose a Harvest craft and press F7;
   - app verifies the item.
8. Any failure must appear as a manual wait with a specific reason and must not retry a world click.

---

## 16. Open decisions

- Exact auto-close order and whether the inventory close button exists in the current UI. If it does not, use the `I` key and add a `press_key` backend action.
- Whether to keep the raw `station` / `harvest_station` fields for backward compatibility (loaded but ignored) or remove them from the UI entirely.
- Whether to add the optional “direct click if the target is outside the panels” path, or always auto-close first. Current decision: **auto-close first**, with direct click as an optional optimization.
- Whether to add screen-capture panel probes in Phase 2 or defer to Phase 5.
