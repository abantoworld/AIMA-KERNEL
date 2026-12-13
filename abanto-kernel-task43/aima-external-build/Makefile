# Out-of-Tree Non-Destructive Makefile for Frozen AIMA 1.0.0-RC1
# Keeps all build outputs inside aima-external-build/build/ and target/.

FROZEN_SRC := ../AIMA-1.0.0-RC1
CC ?= gcc
CFLAGS ?= -std=c11 -Wall -Wextra -Werror -pedantic -O3 -I$(FROZEN_SRC)/include -fPIC
LDFLAGS ?= -lpthread -ldl -lm
RM ?= rm -rf

BUILD_DIR ?= build
OBJ_DIR := $(BUILD_DIR)/obj
LIB_DIR := $(BUILD_DIR)/lib
BIN_DIR := $(BUILD_DIR)/bin

TARGET_STATIC := $(LIB_DIR)/libaima.a
TARGET_SHARED := $(LIB_DIR)/libaima.so
C_TEST_SRC := $(FROZEN_SRC)/tests/c_abi_interop_test.c
C_TEST_OBJ := $(OBJ_DIR)/c_abi_interop_test.o
C_TEST_BIN := $(BIN_DIR)/c_abi_interop_test

.PHONY: all c-syntax c-object rust-build rust-test verify-symbols test clean

all: rust-build verify-symbols c-object test

c-syntax:
	$(CC) $(CFLAGS) -fsyntax-only $(FROZEN_SRC)/include/aima/*.h $(C_TEST_SRC)

c-object: $(C_TEST_OBJ)

$(OBJ_DIR) $(LIB_DIR) $(BIN_DIR):
	@mkdir -p $@

$(C_TEST_OBJ): $(C_TEST_SRC) $(FROZEN_SRC)/include/aima/*.h | $(OBJ_DIR)
	$(CC) $(CFLAGS) -c $(C_TEST_SRC) -o $@

rust-build: | $(LIB_DIR)
	@command -v cargo >/dev/null 2>&1 || { echo "[ERROR] cargo not installed; cannot compile Rust crate."; exit 127; }
	cargo build --release
	cp target/release/libaima.a $(TARGET_STATIC)
	cp target/release/libaima.so $(TARGET_SHARED)

rust-test:
	@command -v cargo >/dev/null 2>&1 || { echo "[ERROR] cargo not installed; cannot execute Rust tests."; exit 127; }
	cargo test

verify-symbols: $(TARGET_SHARED)
	@SYM_COUNT=$$(nm -D --defined-only $(TARGET_SHARED) | grep -E ' T (aima|afpm|aome|anme)_' | wc -l); \
	echo "[AIMA] Exported C ABI symbols: $$SYM_COUNT"; \
	test "$$SYM_COUNT" -ge 42 || { echo "[ERROR] Expected >= 42 exported C ABI symbols, got $$SYM_COUNT"; exit 1; }

$(C_TEST_BIN): $(C_TEST_SRC) $(TARGET_STATIC) | $(BIN_DIR)
	$(CC) $(CFLAGS) $(C_TEST_SRC) $(TARGET_STATIC) -Wl,--gc-sections $(LDFLAGS) -o $@

test: $(C_TEST_BIN) verify-symbols
	$(C_TEST_BIN)

clean:
	$(RM) $(BUILD_DIR) target
