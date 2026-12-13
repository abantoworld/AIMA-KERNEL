cmake_minimum_required(VERSION 3.16)
project(AIMA
    VERSION 1.0.0
    DESCRIPTION "ABANTO Independent Memory Architecture"
    LANGUAGES C
)

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_C_EXTENSIONS OFF)

add_compile_options(
    -Wall
    -Wextra
    -Werror
    -pedantic
    -fPIC
)

include_directories(
    ${CMAKE_CURRENT_SOURCE_DIR}/include
)

set(AIMA_STATIC_LIB ${CMAKE_CURRENT_SOURCE_DIR}/target/release/libaima.a)

add_custom_command(
    OUTPUT ${AIMA_STATIC_LIB}
    COMMAND cargo build --release
    WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}
    COMMENT "[AIMA] Building real Rust C ABI library (libaima.a)"
)

add_custom_target(aima_rust_build ALL DEPENDS ${AIMA_STATIC_LIB})

add_library(aima STATIC IMPORTED GLOBAL)
set_target_properties(aima PROPERTIES
    IMPORTED_LOCATION ${AIMA_STATIC_LIB}
    INTERFACE_INCLUDE_DIRECTORIES ${CMAKE_CURRENT_SOURCE_DIR}/include
)
add_dependencies(aima aima_rust_build)

add_library(aima_interface INTERFACE)
target_include_directories(aima_interface INTERFACE
    $<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}/include>
    $<INSTALL_INTERFACE:include>
)

enable_testing()
add_executable(c_abi_interop_test tests/c_abi_interop_test.c)
target_link_libraries(c_abi_interop_test PRIVATE aima pthread dl m)
add_test(NAME aima_c_abi_interop COMMAND c_abi_interop_test)

add_custom_target(check_baseline
    COMMAND sha256sum -c ${CMAKE_CURRENT_SOURCE_DIR}/docs/PROJECT_BASELINE_SHA256SUMS.txt --quiet
    WORKING_DIRECTORY ${CMAKE_CURRENT_SOURCE_DIR}/..
    COMMENT "[AIMA] Auditing main kernel baseline checksums for zero modification"
)
