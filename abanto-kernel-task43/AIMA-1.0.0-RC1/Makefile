# ABANTO Independent Memory Architecture (AIMA) Standalone Makefile
# Copyright (C) 2026 ABANTO Project. All rights reserved.

CC ?= gcc
CFLAGS ?= -std=c11 -Wall -Wextra -Werror -pedantic -O3 -Iinclude -fPIC
LDFLAGS ?= -lpthread -ldl -lm
RM ?= rm -rf

BUILD_DIR ?= build
LIB_DIR ?= $(BUILD_DIR)/lib
BIN_DIR ?= $(BUILD_DIR)/bin

HEADERS = $(wildcard include/aima/*.h)
RUST_SRCS = $(shell find src -type f -name '*.rs') Cargo.toml
TARGET_STATIC = $(LIB_DIR)/libaima.a
TARGET_SHARED = $(LIB_DIR)/libaima.so
C_TEST_SRC = tests/c_abi_interop_test.c
C_TEST_BIN = $(BIN_DIR)/c_abi_interop_test

.PHONY: all clean test check-baseline verify-symbols help

all: check-baseline $(TARGET_STATIC) $(TARGET_SHARED) verify-symbols
	@echo "=========================================================="
	@echo "AIMA C ABI & STATIC/SHARED LIBRARY BUILD: COMPLETE"
	@echo "=========================================================="

$(BUILD_DIR):
	@mkdir -p $(LIB_DIR) $(BIN_DIR)

$(TARGET_STATIC) $(TARGET_SHARED): $(BUILD_DIR) $(RUST_SRCS) $(HEADERS)
	@echo "[AIMA] Building real Rust staticlib & cdylib via Cargo (--release)..."
	@cargo build --release
	@cp target/release/libaima.a $(TARGET_STATIC)
	@cp target/release/libaima.so $(TARGET_SHARED)
	@echo "[AIMA] Libraries ready: $(TARGET_STATIC), $(TARGET_SHARED)"

verify-symbols: $(TARGET_SHARED)
	@echo "[AIMA] Verifying 42 exported C ABI symbols in $(TARGET_SHARED)..."
	@SYM_COUNT=$$(nm -D --defined-only $(TARGET_SHARED) | grep -E ' T (aima|afpm|aome|anme)_' | wc -l); \
	echo "[AIMA] Exported AIMA C ABI symbols: $$SYM_COUNT"; \
	test "$$SYM_COUNT" -ge 42 || (echo "[AIMA] ERROR: Expected >= 42 exported C ABI symbols, got $$SYM_COUNT" && exit 1)

$(C_TEST_BIN): $(C_TEST_SRC) $(TARGET_STATIC) $(HEADERS)
	@mkdir -p $(BIN_DIR)
	@$(CC) $(CFLAGS) $(C_TEST_SRC) $(TARGET_STATIC) -Wl,--gc-sections $(LDFLAGS) -o $@

check-baseline:
	@echo "[AIMA] Verifying strict isolation from main ABANTO OS Kernel..."
	@cd .. && sha256sum -c abanto-independent-memory/docs/PROJECT_BASELINE_SHA256SUMS.txt --quiet && echo "[AIMA] ISOLATION AUDIT: PASS (Main kernel files completely untouched)" || (echo "[AIMA] ERROR: Main kernel modification detected!" && exit 1)

test: check-baseline $(C_TEST_BIN) verify-symbols
	@echo "[AIMA] Executing compiled C11 ABI interoperability test suite..."
	@$(C_TEST_BIN)
	@echo "[AIMA] C11 ABI INTEROP SUITE PASSED (100% OK)"

clean:
	@$(RM) $(BUILD_DIR)
	@echo "[AIMA] Build directory cleaned."

help:
	@echo "ABANTO Independent Memory Architecture (AIMA) Build Targets:"
	@echo "  make all            - Verify baseline, compile real libaima.a/libaima.so, check symbols"
	@echo "  make check-baseline - Verify main kernel files remain untouched"
	@echo "  make test           - Compile & execute C11 interop test against libaima.a"
	@echo "  make clean          - Remove build artifacts"
