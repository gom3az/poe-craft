# Map Batch Crafting Sequence Diagram

Sequence diagram of the map crafting loop (`start_map_batch` -> `MapBatchEngine::run`), including cached orb verification, Shift-hold orb reuse, stale-copy protection, Stash `Alch+Scour` batch passes, and Exalt slamming.

```mermaid
sequenceDiagram
    autonumber
    actor User
    participant GUI as GUI (start_map_batch)
    participant ModDB as ModDb
    participant Engine as MapBatchEngine (BatchRunner)
    participant Game as PoE Window & Clipboard
    participant Parser as parse_item & MatchRule

    User->>GUI: Start Map Batch (F7)
    GUI->>GUI: Validate calibrated slots (incl. exalt if Exalt Slam on)
    GUI->>ModDB: build_map_mod_rules(unwanted_ids, wanted_ids)
    ModDB-->>GUI: Distinctive unwanted lines & concept-grouped wanted regexes
    GUI->>Engine: run(MapBatchConfig)

    alt Stash + AlchScour (Non-Shift Batch-Pass Fallback)
        Engine->>Game: Ensure Maps tab + Tier once (click tab + 2x tier)
        Engine->>Game: Scan tier cells (1st empty tail cutoff / max_maps)
        opt Unidentified maps found
            Engine->>Game: Pick up Wisdom once (cached verify) + Shift-click all unid maps
            Engine->>Game: Re-scan identified maps
        end
        loop While pending maps & rolls < max_rolls_per_map
            opt Non-normal pending maps exist
                Engine->>Game: Pick up Scour once + Shift-click all non-normal pending maps
            end
            Engine->>Game: Pick up Alch once + Shift-click all pending maps
            Engine->>Game: Evaluate pending maps (Ctrl+C + stale check)
            opt Rare GOOD map & use_exalt_slam
                Engine->>Game: Pick up Exalt once + Shift-slam (Ctrl+Alt+C) up to 6 mods
                Note over Engine: If Exalt hits excluded mod & rolls < max, return to pending pool
            end
        end
    else Shift-Hold Mode (Inventory or Stash: Chaos or Alch+Scour via Alt-Toggle)
        opt Stash Mode
            Engine->>Game: Ensure Maps tab + Tier once at tier start
        end
        loop For each cell in Tier/Inventory grid
            Engine->>Game: Copy cell (skip move if already hovered)
            alt Unidentified
                Engine->>Game: Apply Wisdom (cached verify) + re-copy
            end
            loop while !item_ok and rolls_on_map < max_rolls_per_map
                alt AlchScour with Shift
                    Engine->>Game: Hold Shift + Alch (1x pickup); hold Alt+Click (Scour) -> release Alt+Click (Alch)
                else Chaos
                    Engine->>Game: Hold Shift + Chaos (1x pickup); Left-click cell
                end
                Engine->>Game: copy_after_roll (stale retry)
            end
            opt item_ok && rare && use_exalt_slam
                Engine->>Game: Shift-slam Exalt (Ctrl+Alt+C) up to 6 mods; reroll if excluded mod hit
            end
        end
    end
```
