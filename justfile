default:
    @just --list

build:
    cargo build

release:
    cargo build --release

run *args:
    cargo run -- {{args}}

check:
    cargo check --workspace --all-targets

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace

ci: fmt-check lint test

nix-fmt:
    nix fmt

clean:
    cargo clean

agent-version:
    goose --version

agent-check:
    goose acp --help

# Run once: choose provider and model. Wings spawns `goose acp` itself.
agent-configure:
    goose configure
