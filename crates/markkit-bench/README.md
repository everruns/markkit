# markkit-bench

End-to-end benchmark harness for markkit extraction. Runs in-process over a
generated corpus (HTML, DOCX, XLSX, ODS, format detection) and reports, per case:

- latency: mean, median, stddev, min, max
- ops/sec and input throughput (MiB/s)
- heap allocations per operation: count, bytes requested, peak live heap
- process peak RSS (Linux)

## Usage

```bash
just bench native                                  # run + save (20 iterations, 3 warmup)
just bench native --iterations 100 --warmup 10     # more accurate, save
just bench native --category html --no-save        # explore, nothing saved
just bench-cases                                   # list cases
just bench html-renderer                           # tree vs auto HTML renderer on WCXB (bin html-renderer)
```

Or directly: `cargo run -p markkit-bench --release -- --help`.

## Results

Saved runs live in [`benchmarks/results/native/`](../../benchmarks/results/native/) as
`<date>-<moniker>[-<label>].{json,md}` and are committed. Compare runs from the
same moniker only. Commit a fresh run with performance-relevant PRs. All suites:
[`benchmarks/README.md`](../../benchmarks/README.md).

Design and metric definitions: `knowledge/operations/performance-results.md`.

## Latest baseline (vm, linux x86_64, 4 CPUs, 2026-10-27)

20 iterations, 3 warmup, release. Full report:
[`2026-10-27-vm-linux-x86_64.md`](../../benchmarks/results/native/2026-10-27-vm-linux-x86_64.md).
Last column: the 0.1.1 baseline ([`2026-10-26-vm-linux-x86_64-2.md`](../../benchmarks/results/native/2026-10-26-vm-linux-x86_64-2.md)).

| Case | Input | Mean | Ops/s | Throughput | Allocs/op | Peak heap | Allocs / peak in 0.1.1 |
|------|------:|-----:|------:|-----------:|----------:|----------:|------:|
| HTML article (fixture) | 881 B | 54 µs | 18,375 | 15 MiB/s | 158 | 22 KiB | 213 / 28 KiB |
| HTML blog post with nav/scripts | 15 KiB | 690 µs | 1,449 | 22 MiB/s | 2,505 | 241 KiB | 2,427 / 304 KiB |
| HTML long docs page | 300 KiB | 15.1 ms | 66 | 19 MiB/s | 49,342 | 4.7 MiB | 47,578 / 7.5 MiB |
| HTML 50 tables | 257 KiB | 18.3 ms | 55 | 14 MiB/s | 33,635 | 5.1 MiB | 50,349 / 8.6 MiB |
| HTML mostly boilerplate | 45 KiB | 704 µs | 1,420 | 63 MiB/s | 66 | 252 KiB | 81 / 305 KiB |
| HTML 1000 nested divs | 11 KiB | 512 µs | 1,953 | 20 MiB/s | 551 | 52 KiB | 442 / 147 KiB |
| DOCX memo | 1.4 KiB | 75 µs | 13,401 | 18 MiB/s | 499 | 59 KiB | 733 / 93 KiB |
| DOCX 400-section report | 9 KiB (262 KiB out) | 22.3 ms | 45 | 0.4 MiB/s | 136,866 | 3.9 MiB | 265,791 / 18.5 MiB |
| XLSX 50×5 | 2.8 KiB | 301 µs | 3,321 | 9 MiB/s | 1,165 | 129 KiB | 1,668 / 129 KiB |
| XLSX 3 sheets, 150k cells | 766 KiB | 172 ms | 6 | 4 MiB/s | 512,786 | 21.5 MiB | 782,800 / 24.9 MiB |
| ODS 2000×8 | 70 KiB | 24.5 ms | 41 | 3 MiB/s | 72,498 | 3.0 MiB | 92,515 / 3.0 MiB |
| Format sniffing (DOCX) | 9 KiB | 0.9 µs | 1,076,774 | n/a | 0 | 0 B | 0 / 0 B |
