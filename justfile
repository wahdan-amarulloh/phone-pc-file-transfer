check: fmt clippy test

fmt:
    cargo fmt --all --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    # Includes crates/host-core/tests/guardrail.rs, which fails if host-core
    # gains a window-toolkit dependency (issue #37, ADR 0003).
    cargo test --workspace

# Live mDNS browse tests (issue #75): real multicast on this machine, so they
# do not run in CI. Serialized because the tests share the machine name.
mdns-live:
    cargo test -p host-core --test mdns -- --ignored --test-threads=1
