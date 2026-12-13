cmake_minimum_required(VERSION 3.16)
project(AIMA_OUT_OF_TREE
    VERSION 1.0.0
    DESCRIPTION "Out-of-tree CMake harness for frozen AIMA 1.0.0-RC1"
    LANGUAGES C
)

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_C_EXTENSIONS OFF)

set(AIMA_FROZEN_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../AIMA-1.0.0-RC1")

add_compile_options(
    -Wall
    -Wextra
    -Werror
    -pedantic
    -fPIC
)

include_directories(${AIMA_FROZEN_DIR}/include)

set(AIMA_STATIC_LIB "${CMAKE_CURRENT_SOURCE_DIR}/target/release/libaima.a")

add_custom_command(
    OUTPUT ${AIMA_STATIC_LIB}
    COMMAND cargo build --release
    WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}
    COMMENT "[AIMA] Building frozen Rust C ABI library out-of-tree (libaima.a)"
)

add_custom_target(aima_rust_build ALL DEPENDS ${AIMA_STATIC_LIB})

add_library(aima STATIC IMPORTED GLOBAL)
set_target_properties(aima PROPERTIES
    IMPORTED_LOCATION ${AIMA_STATIC_LIB}
    INTERFACE_INCLUDE_DIRECTORIES "${AIMA_FROZEN_DIR}/include"
)
add_dependencies(aima aima_rust_build)

enable_testing()
add_executable(c_abi_interop_test "${AIMA_FROZEN_DIR}/tests/c_abi_interop_test.c")
target_link_libraries(c_abi_interop_test PRIVATE aima pthread dl m)
add_test(NAME aima_c_abi_interop COMMAND c_abi_interop_test)
