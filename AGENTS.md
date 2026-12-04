# Repository Guidelines

`pvf` is a keyboard-first Rust CLI/TUI PDF viewer.

## Product & UX Principles

Keep the reader's terminal experience central when adding or changing features:

- Target user: someone viewing PDFs in a terminal using keyboard navigation.
- PDF content is the focus; keep chrome, status text, and notices minimal and
  low-noise.
- Prefer immediate, predictable key behavior over extra modes, confirmations,
  or configuration knobs.
- `<esc>` should always back out of transient interactive state cleanly.
- Before implementing a new user-facing feature, align on a brief keystroke
  flow and an ASCII screen sketch of the intended TUI layout and edge states.

## Code First

- Code, types, lints, and tests are the source of truth; do not add prose docs
  that restate module inventories or signatures.
- When an agent or bug exposes a recurring failure mode, push the guardrail
  down into types, clippy lints, CI, or invariant tests instead of adding prose
  rules.
- Prefer one clear implementation path. Do not add fallbacks, aliases, or
  legacy shims unless explicitly requested.

## Tests & Verification

- Test observable behavior and invariants, not internal implementation details
  or mocks that mirror the code—no test is better than a brittle rubber-stamp
  test.
- Write tests as present-tense specs readable without git history; avoid
  bug-history naming (`preserve_existing`, `legacy`, `still`, `no_longer`, etc.).
- Bug-fix flow:
  1. Reproduce the failure first at an observable boundary (a failing
     `tui_scenarios` / CLI / contract test, or `tui-dump` output) before
     editing production code.
  2. Prefer making the bug impossible via types or clippy lints, or folding the
     case into an existing spec/invariant test, rather than adding a one-off
     post-hoc test that affirms the patch.
  3. Prove the fix with real runtime execution, not just passing unit mocks.
- Run headless TUI scenarios with `cargo test tui_scenarios`, or inspect
  rendered terminal frames directly with
  `cargo run --features dev-tools -- tui-dump --pdf <path> --keys "<seq>"`.

## Validation & Git

Install the development tools with `mise install`. For Rust changes, run the
following checks through `mise exec -- <command>` before handoff.

- `cargo fmt --check`
- `cargo test --all-features`
- `cargo clippy --all-targets -- -D warnings`
- `cargo clippy --all-targets --all-features -- -D warnings`

Preferred commit format: `<type>(<scope>): <summary>`. Use `pr-workflow` for
GitHub PR operations.
