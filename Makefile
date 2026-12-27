CARGO ?= cargo

.PHONY: build build-desktop run run-project desktop desktop-x11 doctor test check fmt clean release release-desktop install

build:
	$(CARGO) build

build-desktop:
	$(CARGO) build --features desktop

run:
	$(CARGO) run

run-project:
	$(CARGO) run -- .

desktop:
	$(CARGO) run --features desktop -- desktop

desktop-x11:
	$(CARGO) run --features desktop-x11 -- desktop

doctor:
	$(CARGO) run -- doctor

test:
	$(CARGO) test

check:
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) clippy --features desktop --all-targets -- -D warnings
	$(CARGO) test
	$(CARGO) check --features desktop --all-targets
	$(CARGO) check --features desktop-x11 --all-targets

fmt:
	$(CARGO) fmt

clean:
	$(CARGO) clean

release:
	$(CARGO) build --release

release-desktop:
	$(CARGO) build --release --features desktop

install:
	$(CARGO) install --path .
