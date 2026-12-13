## Summary

<!-- Describe what changed and why. -->

## Verification

- [ ] `node scripts/bump-version.mjs --check`
- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --locked --workspace --all-targets -- -D warnings`
- [ ] `cargo test --locked --workspace -- --test-threads=1`
- [ ] `cargo build --release --workspace --locked`

## Documentation

- [ ] Updated `README.md` or `ARCHITECTURE.md` if behavior, menus, shortcuts, or modules changed
