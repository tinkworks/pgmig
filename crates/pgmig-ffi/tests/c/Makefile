# Builds pgmig-ffi and links the C test against it.
# `make -f tests/c/Makefile`        static link (target/debug/libpgmig_ffi.a)
# `make -f tests/c/Makefile dynamic` dynamic link (target/debug/libpgmig_ffi.dylib/.so)

ROOT := ../..
DEBUG := $(ROOT)/target/debug
CC ?= cc
CFLAGS ?= -std=c11 -Wall -Wextra -O0 -g
# System libraries a Rust staticlib needs when linked into a C program.
SYSLIBS := -lpthread -ldl -lm
ifeq ($(shell uname -s),Darwin)
SYSLIBS += -framework CoreFoundation -framework SystemConfiguration
endif

.PHONY: static dynamic clean

static: $(DEBUG)/test_pgmig_static
	$(DEBUG)/test_pgmig_static

$(DEBUG)/libpgmig_ffi.a:
	cargo build -p pgmig-ffi --manifest-path $(ROOT)/Cargo.toml

$(DEBUG)/test_pgmig_static: tests/c/test_pgmig.c $(ROOT)/crates/pgmig-ffi/pgmig.h $(DEBUG)/libpgmig_ffi.a
	$(CC) $(CFLAGS) -I$(ROOT)/crates/pgmig-ffi tests/c/test_pgmig.c $(DEBUG)/libpgmig_ffi.a $(SYSLIBS) -o $@

DYLIB := $(wildcard $(DEBUG)/libpgmig_ffi.dylib $(DEBUG)/libpgmig_ffi.so)

dynamic: $(DEBUG)/test_pgmig_dynamic
	LD_LIBRARY_PATH=$(DEBUG) DYLD_LIBRARY_PATH=$(DEBUG) $(DEBUG)/test_pgmig_dynamic

$(DEBUG)/test_pgmig_dynamic: tests/c/test_pgmig.c $(ROOT)/crates/pgmig-ffi/pgmig.h $(DEBUG)/libpgmig_ffi.a
	$(CC) $(CFLAGS) -I$(ROOT)/crates/pgmig-ffi tests/c/test_pgmig.c -L$(DEBUG) -lpgmig_ffi $(SYSLIBS) -o $@

clean:
	rm -f $(DEBUG)/test_pgmig_static $(DEBUG)/test_pgmig_dynamic
