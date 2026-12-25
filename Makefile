.PHONY: build release test check

# Debug binary: target/debug/hermes (scripts/hermes runs it)
build:
	cargo build -p hermes-cli

# Release binary: target/release/hermes
release:
	cargo build --release -p hermes-cli

test:
	cargo test --workspace

check:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings
