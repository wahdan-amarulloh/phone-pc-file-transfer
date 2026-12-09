check: fmt clippy test

fmt:
    cargo fmt --all --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    # Includes crates/host-core/tests/guardrail.rs, which fails if host-core
    # gains a window-toolkit dependency (issue #37, ADR 0003).
    cargo test --workspace
