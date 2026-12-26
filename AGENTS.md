# Contributor guidance

Keep compatibility with the Rust minimum in `Cargo.toml`. Run
`cargo fmt --check`, `cargo test --locked`, and
`cargo clippy --all-targets --locked -- -D warnings`. GitHub Actions verifies Rust 1.85.0 compatibility.
Keep the minimum-version job in sync with `Cargo.toml`. To reproduce it locally
with that toolchain installed, run `cargo +1.85.0 test --locked`.

Validate paging with synthetic input, disposable files and a stub `less`
on the test command’s path. Preserve byte-for-byte plain output, the fallback
when automatic paging cannot start, and distinct pager and input errors.
