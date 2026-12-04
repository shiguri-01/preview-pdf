---
name: bench
description: Run or compare pvf headless benchmarks and interpret performance reports.
---

# Bench

Use `cargo run --release --features dev-tools -- perf` as the entry point,
`benches/fixtures/` as the fixture source, and `target/bench/` for generated
fixtures and reports.

Choose the smallest run that answers the measurement question. Run benchmarks
sequentially to avoid contention and keep unrelated variables stable.

Keep performance diagnostics separate from correctness tests: unit tests may
validate report schema and scenario parsing, never timing or throughput numbers.

Report the metrics relevant to the question along with reproduction context:
command, fixture, scenarios, warmup, iterations, output path, and comparison
axis.
