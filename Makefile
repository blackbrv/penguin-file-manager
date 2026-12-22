PREFIX ?= /usr/local
DESTDIR ?=
CARGO ?= cargo
ID = org.penguin.FileManager
BIN = penguin-file-manager
SHARE = $(DESTDIR)$(PREFIX)/share

all:
	$(CARGO) build --release --locked

check:
	$(CARGO) test --locked

# Doesn't build, so `sudo make install` never runs cargo as root.
install:
	install -Dm755 target/release/$(BIN) $(DESTDIR)$(PREFIX)/bin/$(BIN)
	install -Dm644 data/$(ID).desktop $(SHARE)/applications/$(ID).desktop
	install -Dm644 data/$(ID).metainfo.xml $(SHARE)/metainfo/$(ID).metainfo.xml
	install -Dm644 data/icons/$(ID).svg $(SHARE)/icons/hicolor/scalable/apps/$(ID).svg
	install -Dm644 data/icons/$(ID)-symbolic.svg $(SHARE)/icons/hicolor/symbolic/apps/$(ID)-symbolic.svg
ifeq ($(DESTDIR),)
	-update-desktop-database -q $(SHARE)/applications
	-gtk-update-icon-cache -qtf $(SHARE)/icons/hicolor
endif

uninstall:
	rm -f $(DESTDIR)$(PREFIX)/bin/$(BIN) $(SHARE)/applications/$(ID).desktop $(SHARE)/metainfo/$(ID).metainfo.xml \
		$(SHARE)/icons/hicolor/scalable/apps/$(ID).svg $(SHARE)/icons/hicolor/symbolic/apps/$(ID)-symbolic.svg

.PHONY: all check install uninstall
