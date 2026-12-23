# vscode-api-tests on the port

Written by `port/tools/extensions/api-tests --ext-host-runtime rust` at dbe30a1149c-dirty on 2026-12-23, `SHELL=/bin/bash`, Rust host (`rscode-exthost`), built-in extensions and test extension from the reference checkout. Reference: `port/results/extensions/api-tests-reference.md` (folder 366/47/0, workspace 4/0/0).

SC-002 compares this table per suite against the Bun run on the same build (`port/results/extensions/api-tests.md`). The Rust lane drops `browser.test.js` and `browser.tools.test.js` (removed-feature suites) and `proxy.test.js` (in-target but needs real `https`): their top-level `require('http')`/`require('https')` hits the FR-011 named gap and would sink mocha's eager load phase. 37 reference tests report as not-reached until `http`/`https` land; closing the proxy 3 is part of the FR-011 follow-up.

Not reached: tests of the reference run (413 folder, 4 workspace) the port did not get to before the suite ended.

| suite | passing | pending | failing | not reached | run |
|-------|---------|---------|---------|-------------|-----|
| api-folder | 38 | 22 | 260 | 93 | exit 1 after 557s |
| api-workspace | 0 | 0 | 4 | 0 | exit 1 after 2s |

Bun host on the same build (`port/results/extensions/api-tests.md`), the SC-002 baseline:

| suite | passing | pending | failing | not reached | run |
|-------|---------|---------|---------|-------------|-----|
| api-folder | 340 | 47 | 26 | 0 | exit 1 after 99s |
| api-workspace | 4 | 0 | 0 | 0 | exit 0 after 1s |
