# Graph Report - .  (2026-06-16)

## Corpus Check
- Corpus is ~3,995 words - fits in a single context window. You may not need a graph.

## Summary
- 90 nodes · 130 edges · 17 communities detected
- Extraction: 100% EXTRACTED · 0% INFERRED · 0% AMBIGUOUS
- Token cost: 0 input · 0 output

## Community Hubs (Navigation)
- [[_COMMUNITY_Clock Types|Clock Types]]
- [[_COMMUNITY_Token Amount Types|Token Amount Types]]
- [[_COMMUNITY_Math Functions|Math Functions]]
- [[_COMMUNITY_Signal Engine Tests|Signal Engine Tests]]
- [[_COMMUNITY_Threshold Signal Engine|Threshold Signal Engine]]
- [[_COMMUNITY_Signal Engine Types|Signal Engine Types]]
- [[_COMMUNITY_Compile Fail Tests|Compile Fail Tests]]
- [[_COMMUNITY_Fixed Offset Timestamp|Fixed Offset Timestamp]]
- [[_COMMUNITY_Naive Timestamp|Naive Timestamp]]
- [[_COMMUNITY_Telemetry|Telemetry]]
- [[_COMMUNITY_Main Binary|Main Binary]]
- [[_COMMUNITY_Data Source|Data Source]]
- [[_COMMUNITY_Notify|Notify]]
- [[_COMMUNITY_Core Library|Core Library]]
- [[_COMMUNITY_Config|Config]]
- [[_COMMUNITY_Observer|Observer]]
- [[_COMMUNITY_Signal Library|Signal Library]]

## God Nodes (most connected - your core abstractions)
1. `point()` - 14 edges
2. `engine()` - 14 edges
3. `ts()` - 9 edges
4. `TokenAmount` - 6 edges
5. `from_decimal_round_trip()` - 4 edges
6. `Timestamp` - 4 edges
7. `FakeClock` - 4 edges
8. `fakeclock_advance_changes_now()` - 4 edges
9. `fakeclock_advance_zero_is_noop()` - 4 edges
10. `signal_on_dislocation()` - 4 edges

## Surprising Connections (you probably didn't know these)
- `signal_on_dislocation()` --calls--> `point()`  [EXTRACTED]
  crates/signal/src/engine.rs → crates/signal/src/engine.rs  _Bridges community 3 → community 4_
- `negative_elapsed_does_not_fire()` --calls--> `point()`  [EXTRACTED]
  crates/signal/src/engine.rs → crates/signal/src/engine.rs  _Bridges community 3 → community 5_

## Communities

### Community 0 - "Clock Types"
Cohesion: 0.2
Nodes (13): Clock, ClockError, FakeClock, fakeclock_advance_changes_now(), fakeclock_advance_duration_exceeding_timedelta_range_errors(), fakeclock_advance_past_max_representable_instant_errors(), fakeclock_advance_zero_is_noop(), fakeclock_returns_set_time() (+5 more)

### Community 1 - "Token Amount Types"
Cohesion: 0.16
Nodes (7): from_decimal_basic(), from_decimal_round_trip(), new_valid(), to_decimal_basic(), to_decimal_overflow_errors(), to_decimal_zero_decimals(), TokenAmount

### Community 2 - "Math Functions"
Cohesion: 0.15
Nodes (3): MathError, pct_change(), pct_change_asymmetric_down()

### Community 3 - "Signal Engine Tests"
Cohesion: 0.31
Nodes (11): engine(), no_reference_yields_no_signal(), no_signal_on_calm_market(), point(), threshold_boundary_equal_does_not_fire(), threshold_boundary_just_over_fires(), time_windowed_move_does_not_fire_outside_window(), time_windowed_move_fires_within_window() (+3 more)

### Community 4 - "Threshold Signal Engine"
Cohesion: 0.33
Nodes (4): signal_on_dislocation(), signal_on_downward_dislocation(), ThresholdSignalEngine, zero_elapsed_fires_if_threshold_exceeded()

### Community 5 - "Signal Engine Types"
Cohesion: 0.33
Nodes (5): MarketSnapshot, negative_elapsed_does_not_fire(), PricePoint, Signal, SignalEngine

### Community 6 - "Compile Fail Tests"
Cohesion: 1.0
Nodes (0): 

### Community 7 - "Fixed Offset Timestamp"
Cohesion: 1.0
Nodes (0): 

### Community 8 - "Naive Timestamp"
Cohesion: 1.0
Nodes (0): 

### Community 9 - "Telemetry"
Cohesion: 1.0
Nodes (0): 

### Community 10 - "Main Binary"
Cohesion: 1.0
Nodes (0): 

### Community 11 - "Data Source"
Cohesion: 1.0
Nodes (0): 

### Community 12 - "Notify"
Cohesion: 1.0
Nodes (0): 

### Community 13 - "Core Library"
Cohesion: 1.0
Nodes (0): 

### Community 14 - "Config"
Cohesion: 1.0
Nodes (0): 

### Community 15 - "Observer"
Cohesion: 1.0
Nodes (0): 

### Community 16 - "Signal Library"
Cohesion: 1.0
Nodes (0): 

## Knowledge Gaps
- **7 isolated node(s):** `ClockError`, `Clock`, `MathError`, `PricePoint`, `MarketSnapshot` (+2 more)
  These have ≤1 connection - possible missing edges or undocumented components.
- **Thin community `Compile Fail Tests`** (2 nodes): `timestamp_rejects_naive_and_non_utc_zoned_datetimes()`, `compile_fail.rs`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Fixed Offset Timestamp`** (2 nodes): `timestamp_from_fixed_offset.rs`, `main()`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Naive Timestamp`** (2 nodes): `timestamp_from_naive.rs`, `main()`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Telemetry`** (2 nodes): `lib.rs`, `init()`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Main Binary`** (2 nodes): `main.rs`, `main()`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Data Source`** (1 nodes): `lib.rs`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Notify`** (1 nodes): `lib.rs`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Core Library`** (1 nodes): `lib.rs`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Config`** (1 nodes): `lib.rs`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Observer`** (1 nodes): `lib.rs`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.
- **Thin community `Signal Library`** (1 nodes): `lib.rs`
  Too small to be a meaningful cluster - may be noise or needs more connections extracted.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `engine()` connect `Signal Engine Tests` to `Threshold Signal Engine`, `Signal Engine Types`?**
  _High betweenness centrality (0.010) - this node is a cross-community bridge._
- **Why does `point()` connect `Signal Engine Tests` to `Threshold Signal Engine`, `Signal Engine Types`?**
  _High betweenness centrality (0.008) - this node is a cross-community bridge._
- **What connects `ClockError`, `Clock`, `MathError` to the rest of the system?**
  _7 weakly-connected nodes found - possible documentation gaps or missing edges._