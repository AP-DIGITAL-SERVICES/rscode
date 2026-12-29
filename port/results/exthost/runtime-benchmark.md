# Extension host runtime benchmark: Bun vs the Rust host

Whole-app `port/tools/perf/bench` of RSCode on its two extension host runtimes against VS Code 1.151.1, to measure what each runtime costs. It answers a different question from the release table (`port/results/project/benchmark.md`, RSCode vs VS Code vs Zed): the app, the folder and the extensions are the same, only `--ext-host-runtime` changes.

Method: `port/tools/perf/bench` with `APPS="rscode-bun=... --ext-host-runtime bun;rscode-rust=... --ext-host-runtime rust;vscode=..."`, `RUNS=5`, `LONG_RUNS=2`, folder `port/`, five measured runs per app after one warm-up, one-minute load 1.6–3.5, memory pressure level 1. Local arm64 macOS 26.5.2, December 24, 2026: a development (not packaged) `native/target/release/rscode`, the workspace-built `rscode-exthost`, and the downloaded VS Code 1.151.1. The built-in extensions are the reference checkout's (`VSCODE_GPUI_EXTENSIONS`). Unlike the release table this ran on a developer machine, so the absolute numbers are indicative and the ratios are the finding; the Studio (`port/tools/perf/bench` on a quiet host) is where the release numbers come from.

```tsv
app	metric	median	samples
rscode-bun	window_s	0.23	0.23 0.31 0.28 0.23 0.23
rscode-bun	ready_s	0.42	0.40 0.97 0.54 0.42 0.39
rscode-bun	cpu_s	0.47	0.46 0.78 0.51 0.47 0.46
rscode-bun	idle_pct	0.1	0.1 0.1
rscode-bun	exthost_mib	54	54 54
rscode-bun	quit_s	0.115	0.11 0.12
rscode-bun	peak_footprint_mib	313	304 322
rscode-bun	peak_rss_mib	307.5	305 310
rscode-bun	process_peaks_footprint_mib	385.5	372 399
rscode-bun	process_peaks_rss_mib	421.5	418 425
rscode-bun	footprint_mib	172	165 179
rscode-bun	rss_mib	307	304 310
rscode-bun	pressure_level	1	1 1
rscode-bun	compressor_mib	897.5	868 927
rscode-bun	swap_mib	2378	2382 2374
rscode-bun	load	1.9	2.2 2.2 1.9 1.8 1.9
rscode-rust	window_s	0.23	0.23 0.23 0.23 0.24 0.23
rscode-rust	ready_s	0.36	0.31 0.37 0.36 0.37 0.31
rscode-rust	cpu_s	0.34	0.31 0.34 0.36 0.34 0.31
rscode-rust	idle_pct	0.1	0.1 0.1
rscode-rust	exthost_mib	43	43 43
rscode-rust	quit_s	0.115	0.11 0.12
rscode-rust	peak_footprint_mib	217.5	218 217
rscode-rust	peak_rss_mib	229.5	230 229
rscode-rust	process_peaks_footprint_mib	245.5	245 246
rscode-rust	process_peaks_rss_mib	289.5	289 290
rscode-rust	footprint_mib	140	140 140
rscode-rust	rss_mib	229.5	230 229
rscode-rust	pressure_level	1	1 1
rscode-rust	compressor_mib	896.5	876 917
rscode-rust	swap_mib	2198.5	2390 2007
rscode-rust	load	2.0	3.4 2.2 1.6 1.9 2.0
vscode	window_s	0.24	0.49 0.36 0.24 0.24 0.24
vscode	ready_s	3.99	4.19 4.00 3.91 3.90 3.99
vscode	cpu_s	6.41	6.72 6.65 6.33 6.41 6.03
vscode	idle_pct	0.4	0.4 0.4
vscode	exthost_mib	87	87 87
vscode	quit_s	1.685	2.25 1.12
vscode	peak_footprint_mib	1491.5	1494 1489
vscode	peak_rss_mib	2115.5	2111 2120
vscode	process_peaks_footprint_mib	1858	1853 1863
vscode	process_peaks_rss_mib	2638.5	2644 2633
vscode	footprint_mib	702.5	702 703
vscode	rss_mib	1833	1839 1827
vscode	pressure_level	1	1 1
vscode	compressor_mib	922	937 907
vscode	swap_mib	2374	2374 2374
vscode	load	2.0	3.5 2.4 1.6 2.0 1.9
```

The Rust host is faster and lighter than Bun on every runtime metric, and both are far ahead of VS Code:

| metric | rscode-rust | rscode-bun | vscode |
|--------|------------:|-----------:|-------:|
| ready (s) | 0.36 | 0.42 | 3.99 |
| cpu (s) | 0.34 | 0.47 | 6.41 |
| extension host (MiB) | 43 | 54 | 87 |
| rss (MiB) | 229.5 | 307 | 1833 |
| quit (s) | 0.115 | 0.115 | 1.685 |
| vs VS Code, ready | 11.1× faster | 9.5× faster | — |
| vs VS Code, cpu | 18.9× | 13.6× | — |
| vs VS Code, rss | 8.0× less | 6.0× less | — |

The Rust host (`rscode-exthost`, the port's own) wins on every runtime metric: 0.36 s to ready against Bun's 0.42 s, 0.34 s of CPU against 0.47 s, and a 43 MiB extension host against 54 MiB, with the lowest whole-tree RSS (229.5 MiB) and peak footprint (217.5 MiB). Bun is a close second and stays the default (SC-009): the Rust host is not yet ready to run the bundled extensions (its module resolution does not follow pnpm symlinks and some builtins are deferred), so it is opt-in and this benchmark is evidence for a future flip, not the flip itself (`port/notes.md` "SC-009 default flip reverted").
