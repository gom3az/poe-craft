# Map Batch Crafting Sequence Diagram

Sequence diagram of the map crafting loop (`start_map_batch` -> `MapBatchEngine::run`), including non-map prechecks, `Monster Level` / boilerplate filtering, `Ctrl+Alt+C` affix counting for Exalt slamming, and re-rolling on a bad Exalt slam.

```mermaid
sequenceDiagram
    autonumber
    actor User
    participant GUI as GUI (start_map_batch)
    participant ModDB as ModDb
    participant Engine as MapBatchEngine
    participant Game as PoE Window & Clipboard
    participant Parser as parse_item & MatchRule

    User->>GUI: Start Map Batch (F7)
    GUI->>GUI: Validate calibrated slots (incl. exalt if Exalt Slam on)
    GUI->>ModDB: build_map_mod_rules(unwanted_ids, wanted_ids)
    ModDB-->>GUI: Distinctive unwanted lines & concept-grouped wanted regexes
    GUI->>Engine: run(MapBatchConfig)

    loop For each cell in Tier/Inventory grid
        Engine->>Game: Hover cell + Ctrl+C (copy_item_at)
        Game-->>Engine: Raw clipboard text
        Engine->>Parser: parse_item(raw)
        Note over Parser: Skips Monster Level, Atlas Drops,<br/>Travel to a Map; extracts explicit_lines
        Parser-->>Engine: ParsedItem

        alt Not a map (is_map_item == false)
            Engine->>User: Skip cell ("not a map (skipped)")
        else Unidentified
            Engine->>Game: Apply Wisdom + re-copy (Ctrl+C)
        end

        alt Still not a map or Corrupted
            Engine->>User: Skip cell
        else Valid Map
            loop map_cycle (while rolls_on_map < max_rolls_per_map)
                Engine->>Parser: evaluate(item, rule)
                Parser-->>Engine: item_ok (all wanted match, no unwanted match)

                loop while !item_ok and rolls_on_map < max_rolls_per_map
                    Engine->>Game: Apply Alch/Scour or Chaos orb
                    Engine->>Game: Re-copy cell (Ctrl+C)
                    Engine->>Parser: parse_item + is_map_item + evaluate
                    alt !is_map_item
                        Engine->>User: Skip cell ("not a map (skipped)")
                    end
                end

                alt !item_ok (max rolls reached)
                    Engine->>User: Mark BAD
                else item_ok && rare && use_exalt_slam
                    opt !working_item.is_advanced
                        Engine->>Game: Copy cell with Ctrl+Alt+C (copy_item_at_mode)
                        Engine->>Parser: parse_item (populates item.mods affixes)
                    end

                    loop while explicit_mod_count(item.mods) < 6
                        Engine->>Game: Apply Exalt orb
                        Engine->>Game: Copy cell with Ctrl+Alt+C
                        Engine->>Parser: parse_item + is_map_item + evaluate
                        alt !ok (Exalt hit excluded mod)
                            alt rolls_on_map < max_rolls_per_map
                                Note over Engine: Break inner loop & continue map_cycle to re-roll
                            else Max rolls reached
                                Note over Engine: Mark final_good = false
                            end
                        end
                    end
                end
            end

            alt final_good
                Engine->>User: Mark GOOD (mods, rolls, exalts)
            else
                Engine->>User: Mark BAD
            end
        end
    end
```
