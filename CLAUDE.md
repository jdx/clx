# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build Commands

```bash
cargo build              # Build (never use --release)
cargo test               # Run all tests
cargo test test_name     # Run a single test
cargo clippy             # Lint
cargo run --example progress      # Run progress demo
cargo run --example styling       # Run styling demo
cargo run --example osc_progress  # Run OSC progress demo
cargo run --example right_align   # Run right-align demo
```

## Diagnostics

```bash
CLX_TRACE_LOG=frames.jsonl cargo run --example progress  # Capture frame output
CLX_TRACE_LOG=f.jsonl CLX_TRACE_RAW=1 cargo run ...      # Keep ANSI codes
```

## Architecture

clx is a library for building CLI applications with rich terminal output. The core modules are:

- **progress** (`src/progress.rs`) - Hierarchical progress indicators with spinners. Uses Tera templates for rendering job bodies. Key types: `ProgressJobBuilder` (builder pattern), `ProgressJob` (active job handle), `ProgressStatus` (Running/Done/Failed/etc).

- **osc** (`src/osc.rs`) - OSC 9;4 terminal progress bar integration. Detects supported terminals (Ghostty, VS Code, Windows Terminal, VTE-based) via `TERM_PROGRAM`, `WT_SESSION`, `VTE_VERSION` env vars.

- **style** (`src/style.rs`) - Color/formatting utilities. Functions prefixed with `e` (ecyan, ered, ebold) are for stderr; `n` prefix (ncyan, nred) for stdout.

- **progress_bar** (`src/progress_bar.rs`) - Internal progress bar rendering.

### Progress System Design

The progress system uses a background thread that refreshes the display at 200ms intervals. Jobs are stored in a global `JOBS` vec and rendered hierarchically. Template rendering uses Tera with custom functions (`spinner()`, `progress_bar()`) and filters (`flex`, `flex_fill`).

The `flex` filter truncates content to fit terminal width. The `flex_fill` filter pads content with spaces to push subsequent content right. These work via placeholder tags (`<clx:flex>`, `<clx:flex_fill>`) that get processed after template rendering.

### Diagnostics Module

Located in `src/progress.rs` as `mod diagnostics`. Logs each rendered frame as JSONL with `rendered` (display text) and `jobs` (structured state). Controlled by `CLX_TRACE_LOG` env var. Set `CLX_TRACE_RAW=1` to preserve ANSI codes.

## Releases

Never tag, publish or bump the version by hand. `start-release.yml` cuts `release/<version>` from the newest commit on `main` that passed CI, daily if a release is due (`communique.toml`) or by hand. It starts `release-plz.yml` on `main`, which tests that commit and calls communique's shared workflow. That writes the notes, has the changes reviewed, waits for the maintainer in the environment `release`, publishes, and merges the release back with a merge commit. The name `release-plz.yml` is bound to crates.io's trusted publishing; it doesn't use release-plz.

- Other pull requests can merge meanwhile. They go into the next release.
- Never squash or rebase a release pull request, never force-push its branch, and never merge it by hand: the tag has to stay in `main`'s history.
- The version comes from the conventional commits since the last release: `feat` raises the minor version, `!` the major one, anything else that changes the crate the patch version. CI's `semver` job checks that a pull request's title fits its API changes. After changing the title, repeat that job.
- A breaking change waits for the next major release: ship the compatible part now and write the rest down in `v4.md`. Only the maintainer decides to start v4. Then everything in `v4.md` goes in before the release.
- If a check of the release fails, fix it on `main` and start the release again once CI has passed there. If the version changes by that, close the old release pull request first. If publishing stops halfway, repeat the failed jobs of that run.

## Replies about fixes

When you reply to someone about a fix for a problem they reported, end the reply with this text, above any AI disclosure: "If this works for you, a 👍 is all we need. No need to write up what you tested or how the fix works. If something's still broken or you need something else, say so in the first line, and put any supporting detail in a `<details>` block." Don't list what you haven't tested unless the maintainer needs that person to check it.
