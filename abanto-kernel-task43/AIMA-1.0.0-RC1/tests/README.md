# AIMA Test Suite Directory (`tests/`)

## Standalone Test Harness Overview

This directory contains isolated test harnesses designed to validate AIMA engines without requiring integration into the main kernel tree.

### Test Categories (Planned for Stages 2-7):
* `unit/`: Component-level unit test suites for AFPM, AOME, and ANME.
* `stress/`: 1,000,000-operation concurrency and extreme pathological fragmentation stress runners.
* `adversarial/`: Exploit injections (Use-After-Free, Double-Free, Buffer Overrun).
* `qemu/`: Virtualized bare-metal boot and memory validation scripts.
