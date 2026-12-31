cmake_minimum_required(VERSION 3.20)
project(cooldex_queue LANGUAGES CXX ASM)

if(NOT CMAKE_SYSTEM_NAME STREQUAL "Linux" OR NOT CMAKE_SYSTEM_PROCESSOR MATCHES "^(x86_64|amd64|AMD64)$" OR NOT CMAKE_SIZEOF_VOID_P EQUAL 8)
    message(FATAL_ERROR "The native queue requires Linux x86-64 with the System V ABI")
endif()

add_library(cooldex_queue STATIC queue.S)
target_include_directories(cooldex_queue PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")

add_executable(queue_scenarios scenarios.cpp)
target_link_libraries(queue_scenarios PRIVATE cooldex_queue)
target_compile_features(queue_scenarios PRIVATE cxx_std_20)
set_target_properties(queue_scenarios PROPERTIES CXX_EXTENSIONS OFF)
target_compile_options(queue_scenarios PRIVATE -Wall -Wextra -Wpedantic -Werror)

enable_testing()
foreach(scenario IN ITEMS dispatch receipt navigation election capacity cohort uncertain refusal
                          refused-start late-start retry-start interrupt disconnect full-start intervention unwritten)
    add_test(NAME "${scenario}" COMMAND queue_scenarios "${scenario}")
endforeach()
