# pvf (preview-pdf)

`pvf` is a keyboard-first PDF viewer for the terminal.

```bash
pvf <FILE>
```

## Install

Download a prebuilt binary from the
[GitHub releases](https://github.com/shiguri-01/preview-pdf/releases),
or install from crates.io:

```bash
cargo install preview-pdf
```

## Keymap

| Key | Action |
|---|---|
| `j` / `k` | Next page / Previous page |
| `gg` / `G` | First page / Last page |
| `[count]G` | Go to page `count` |
| `+` / `-` | Zoom in / Zoom out |
| `=` | Reset zoom |
| `H` / `J` / `K` / `L` | Pan |
| `/` | Open search palette |
| `n` / `N` | Next search hit / Previous search hit |
| `<c-o>` / `<c-i>` | History back / History forward |
| `?` | Open help overlay |
| `:` | Open command palette |
| `<esc>` | Cancel current interactive state |
| `q` | Quit |

## Configuration

`pvf` reads TOML configuration from `PVF_CONFIG_PATH`,
`$XDG_CONFIG_HOME/pvf/config.toml`, `$HOME/.config/pvf/config.toml`, or
`%APPDATA%/pvf/config.toml`.

The keymap can be selected with `keymap_preset` and patched with `[[keymap]]`
entries:

```toml
keymap_preset = "default"

[[keymap]]
when = "normal"
key = "j"
command = false

[[keymap]]
when = "normal"
key = "<down>"
command = "next-page"

[[keymap]]
when = "normal"
key = "gg"
command = "first-page"

[[keymap]]
when = "palette"
key = "<esc>"
command = "close-palette"
```

Use the key labels shown in help, such as `G`, `<c-o>`, `<down>`, and
`[count]G`. Common `when` values include `normal`, `help`, `palette`,
`palette.with-input-history`, and `palette.no-input-history`.

## Note

Image quality and compatibility depend on terminal image protocol support such as Kitty, Sixel, or iTerm2.

## Development

With [mise](https://mise.jdx.dev/getting-started.html) installed, install the
development tools and run commands through mise.

```bash
mise install
mise exec -- cargo test
```

If you use direnv for shell activation, run `direnv allow` to load the tools
when you enter the project.
