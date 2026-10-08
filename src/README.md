# KDCP

Ketcom DCP: a free, open-source Digital Cinema Package suite written in Rust. One macOS app
with four modes: Editor, Player, Batch Converter and KDM Creator.

The full design and roadmap is in [../plan.md](../plan.md). Read it before contributing.

## Build and run

All commands run from this `src/` folder.

```bash
cargo run -p kdcp          # open the app
cargo xtask ci             # fmt check, clippy, tests
```

## Layout

- `crates/`: libraries (engine, DCP layer, UI shell, one crate per app mode)
- `apps/kdcp/`: the single `kdcp` binary (GUI by default, CLI with subcommands)
- `assets/brand/`: logos and palette (originals in `../image/`)
- `xtask/`: developer tasks

## Licence

MIT. See [LICENSE](LICENSE) and [ATTRIBUTION.md](ATTRIBUTION.md).
