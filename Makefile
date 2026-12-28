CARGO ?= cargo

.PHONY: build run desktop doctor test check fmt clean release install

# One default binary contains both the terminal and desktop frontends.
build:
	$(CARGO) build

# Terminal UI: hermorah [PATH]
run:
	$(CARGO) run

# Native desktop UI: hermorah desktop
desktop:
	$(CARGO) run -- desktop

doctor:
	$(CARGO) run -- doctor

test:
	$(CARGO) test

check:
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test
	$(CARGO) check --features desktop-x11 --all-targets

fmt:
	$(CARGO) fmt

clean:
	$(CARGO) clean

release:
	$(CARGO) build --release

install:
	$(CARGO) install --path .
