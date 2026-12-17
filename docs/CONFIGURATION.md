# Configuration

Configuration files (4):

- `.gitignore`
- `Cargo.lock`
- `Cargo.toml`
- `src/config.rs`

Environment variable names (values are never read):

| Name | Detail |
|---|---|
| `CARGO_MANIFEST_DIR` | used in `src/observe.rs` |
| `CARGO_PKG_VERSION` | used in `src/main.rs` |
| `HOME` | used in `src/util.rs` |
| `MINIMIZERTOKEN_BIN` | used in `integrations/opencode/plugin/index.ts` |
| `MINIMIZERTOKEN_DISABLE` | used in `integrations/opencode/plugin/index.ts` |
| `MINIMIZERTOKEN_HOME` | used in `src/store.rs` |
| `MINIMIZERTOKEN_QUIET_MS` | used in `integrations/opencode/plugin/index.ts` |
| `OPENCODE_CONFIG_DIR` | used in `src/main.rs` |
| `TE_DISABLE` | used in `integrations/opencode/plugin/index.ts` |
| `TOKENECONOMIZER_HOME` | used in `src/store.rs` |
