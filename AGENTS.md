# Repository Guidelines

`pvf` is a keyboard-first Rust CLI/TUI PDF viewer.

## Product & UX Principles

Keep the reader's terminal experience central when adding or changing features:

- Target user: someone reading papers, technical books, or Typst output in a
  terminal using keyboard navigation.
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

- Write tests as present-tense executable specs for observable contracts and
  invariants (public CLI/TUI behavior, rendering/cache/generation safety,
  parsing, and keymap/command consistency).
- Do not add tests that rubber-stamp internal implementation details or encode
  past bug-fix history in names (`preserve_existing`, `legacy`, `still`,
  `no_longer`, etc.).
- When fixing a bug, strengthen the relevant spec, invariant, or headless TUI
  scenario test rather than adding a narrow internal-plumbing test.
- Run headless TUI scenarios with `cargo test --test tui_scenarios`, or inspect
  rendered terminal frames directly with
  `cargo run --example tui_dump -- --pdf <path> --keys "<seq>"`.

## Validation & Git

Use `nix develop` (or direnv via `.envrc`). Before handoff on Rust changes, run:

- `cargo fmt --check`
- `cargo test`
- `cargo clippy --all-targets --all-features -- -D warnings`

Preferred commit format: `<type>(<scope>): <summary>`. Use `pr-workflow` for
GitHub PR operations.
