# Benchmarks

Measured 2026-10-05 on a 2019 Intel Mac (x86_64), Python 3.11, release build.
Trigger mix: 10 shapes (comparisons, `IN`, tags, arithmetic, `ENDS_WITH`,
event windows, `NOT event … WHERE`, `COUNT`, legacy `state()`/`recent_event()`,
nested boolean groups), cycled across N active EMUs.

## `/ami/decide` end to end (`scripts/bench_decide.py`)

Real uvicorn + local MongoDB/Redis, sequential dry-run decide calls (200 per
cell after 20 warm-up), 26 context atoms. Client latency includes HTTP and
JSON; server columns are the invoke stage timings.

**100 EMUs, ~140 events loaded per call**

| v2 engine | client p50 | client p95 | server total | arbitrate | event planning |
|---|---|---|---|---|---|
| python | 58.3 ms | 72.4 ms | 43.4 ms | 9.2 ms | 6.2 ms |
| shadow | 67.2 ms | 102.9 ms | 50.1 ms | 11.7 ms | 6.6 ms |
| **rust** | **45.2 ms** | **59.4 ms** | **31.2 ms** | **4.7 ms** | **0.8 ms** |

**500 EMUs, ~540 events loaded per call**

| v2 engine | client p50 | client p95 | server total | arbitrate | event planning |
|---|---|---|---|---|---|
| python | 160.1 ms | 319.8 ms | 141.2 ms | 40.3 ms | 32.5 ms |
| shadow | 164.2 ms | 313.5 ms | 144.8 ms | 45.6 ms | 31.8 ms |
| **rust** | **89.5 ms** | **209.8 ms** | **74.0 ms** | **14.9 ms** | **3.6 ms** |

`dsl_version` 3 EMUs (always on the Rust core) measured 45–46 ms / 91 ms p50 in
the same runs. With the Rust engine the remaining server time is MongoDB
reads, event merging, config, billing, and response building — the DSL is no
longer a significant share of a decide call.

## Arbitration only (`scripts/bench_dsl_engine.py`)

`ArbitrationEngine.arbitrate_emus`, p50:

| EMUs | events | python | rust | speedup |
|---|---|---|---|---|
| 10 | 0 | 1.12 ms | 0.54 ms | 2.1x |
| 100 | 0 | 9.49 ms | 2.92 ms | 3.2x |
| 100 | 1,000 | 78.8 ms | 31.5 ms | 2.5x |
| 1,000 | 0 | 70.5 ms | 25.2 ms | 2.8x |
| 1,000 | 1,000 | 551 ms | 68.2 ms | 8.1x |

Small-EMU/large-event cells (10 EMUs, 1,000 events: 14.5 → 14.0 ms) are
dominated by building the evaluation context from atoms, which is the same in
every mode. Shadow mode costs roughly the Python engine plus a small Rust
increment.
