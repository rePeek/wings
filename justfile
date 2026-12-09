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

agent:
    goose serve --host 127.0.0.1 --port 3284

agent-configure:
    goose configure

agent-version:
    goose --version
