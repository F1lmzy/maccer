# Vendored fsearch 0.2.2

Source: https://github.com/noahdunnagan/fsearch at tag `v0.2.2`
(commit `4bc11cef48db33c45cff6578037cadb3a22bdd91`), MIT.

maccer embeds the crate's in-process `Engine` as the files backend. It is
vendored rather than fetched from git so the index format and the one patch
below are reproducible.

## Patches

- `src/query.rs` (`Searcher::fold` / directory chunks): `(a < b).then_some((s, d, b - a))`
  evaluates `b - a` eagerly. When a directory lies outside the requested
  `lo..hi` range this underflows and panics in debug builds. The patched code
  only subtracts inside the `a < b` branch. Release builds wrapped and then
  discarded the value, so behavior is unchanged apart from removing the
  debug panic.
- `Cargo.toml`: the package-local `[profile.release]`/`[profile.profiling]`
  tables are removed. They are ignored for a non-root package and Cargo
  warns about them on every build; the workspace profile applies instead.

No other source changes. `Cargo.lock`, `target/` and `.git/` are omitted.
