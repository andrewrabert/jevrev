set default-list := true

[group: 'test']
test:
  cargo test --tests --workspace --all-targets

[group: 'check']
check:
  cargo check --tests --workspace --all-targets

[group: 'check']
ci: test
  cargo clippy --workspace --all-targets --all-features -- --deny warnings
  cargo fmt --all -- --check
  cargo update --locked --package jevrev

[group: 'misc']
run:
  cargo run

[group: 'misc']
build:
  cargo build

[group: 'misc']
fmt:
  cargo fmt --all

[group: 'check']
outdated:
  cargo outdated --workspace --root-deps-only --exit-code 1

# install jevrev from this checkout
[group: 'misc']
install:
  cargo install --force --path crates/jevrev

[group: 'check']
machete:
  cargo machete

[group: 'check']
clippy:
  cargo clippy --workspace --all-targets --all-features -- --deny warnings
