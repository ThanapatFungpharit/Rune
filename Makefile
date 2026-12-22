# Build and install rune-tui like any other program.
#
#   make                         # optimised build (target/dist/rune-tui; slow, see [profile.dist])
#   make install                 # into ~/.local (no root needed)
#   sudo make install PREFIX=/usr/local
#   make uninstall               # same PREFIX as the install
#   make dist                    # dist/rune-tui-<target>.tar.gz (+ .sha256) for install.sh
#   make check                   # format, clippy and tests of every crate in the repo
#   make check TEST_FEATURES=tui,ltsm-tests   # also the tests that need LINE's ltsm.wasm
#
# Packagers: `make build` then `make install PREFIX=/usr DESTDIR=$pkgdir`.
# Only program files are installed: your session, messages and plugins live
# in ~/.local/share/rune and are never touched by install or uninstall.

PREFIX  ?= $(HOME)/.local
DESTDIR ?=
CARGO   ?= cargo
# A Rust target triple to cross-build for (e.g. x86_64-apple-darwin); empty = this machine.
TARGET  ?=
# Features of `make check`'s test run; add ltsm-tests where LINE's ltsm.wasm is installed.
TEST_FEATURES ?= tui

BINDIR  := $(DESTDIR)$(PREFIX)/bin
DATADIR := $(DESTDIR)$(PREFIX)/share
MANDIR  := $(DATADIR)/man/man1
APPDIR  := $(DATADIR)/applications
ICONDIR := $(DATADIR)/icons/hicolor/scalable/apps

ifeq ($(TARGET),)
BIN := target/dist/rune-tui
else
BIN := target/$(TARGET)/dist/rune-tui
endif

.PHONY: all build install uninstall dist check clean

all: build

build:
	$(CARGO) build --profile dist --locked --features tui --bin rune-tui $(if $(TARGET),--target $(TARGET))

# Builds first (cargo skips it when nothing changed), except as root with a
# binary already built: `sudo make install` after `make` never runs cargo as root.
install:
	@if [ "$$(id -u)" != 0 ] || [ ! -x $(BIN) ]; then $(MAKE) --no-print-directory build; fi
	install -d $(BINDIR) $(MANDIR) $(APPDIR) $(ICONDIR) $(DATADIR)/licenses/rune
	install -m 755 $(BIN) $(BINDIR)/rune-tui
	install -m 644 packaging/rune-tui.1 $(MANDIR)/rune-tui.1
	install -m 644 packaging/rune-tui.desktop $(APPDIR)/rune-tui.desktop
	install -m 644 packaging/rune-tui.svg $(ICONDIR)/rune-tui.svg
	install -m 644 LICENSE $(DATADIR)/licenses/rune/LICENSE
	@if [ -z "$(DESTDIR)" ]; then \
		command -v update-desktop-database >/dev/null && update-desktop-database -q $(APPDIR) || true; \
		command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -qtf $(DATADIR)/icons/hicolor || true; \
	fi
	@case ":$$PATH:" in *":$(PREFIX)/bin:"*) ;; \
		*) echo "note: $(PREFIX)/bin is not on your PATH; add it to run rune-tui by name" ;; esac

uninstall:
	rm -f $(BINDIR)/rune-tui $(MANDIR)/rune-tui.1 $(APPDIR)/rune-tui.desktop \
		$(ICONDIR)/rune-tui.svg $(DATADIR)/licenses/rune/LICENSE
	-rmdir $(DATADIR)/licenses/rune 2>/dev/null

# The archive install.sh deploys (a GitHub release holds one per target).
dist:
	scripts/dist.sh dist

# Everything CI checks, in one go: rune itself and the crates its own commands
# do not build (plugin-sdk, plugins/snippets, the vendored crossterm patch).
# The tests that need LINE's ltsm.wasm run only with TEST_FEATURES=tui,ltsm-tests
# (see CLAUDE.md); the opt-in (#[ignore]) tests that need a real session are not run.
check:
	$(CARGO) fmt --check
	cd plugin-sdk && $(CARGO) fmt --check
	cd plugins/snippets && $(CARGO) fmt --check
	$(CARGO) clippy --locked --all-targets --features tui -- -D warnings
	$(CARGO) test --locked --features $(TEST_FEATURES) --no-fail-fast
	cd plugin-sdk && $(CARGO) clippy --locked --all-targets -- -D warnings && $(CARGO) test --locked
	cd plugins/snippets && $(CARGO) clippy --locked --all-targets -- -D warnings && $(CARGO) test --locked
	cd vendor/crossterm && $(CARGO) test --lib --features event-stream --target-dir ../../target/vendor modify_other_keys

clean:
	$(CARGO) clean
