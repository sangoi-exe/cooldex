cmake_minimum_required(VERSION 3.20)
project(cooldex_chat LANGUAGES CXX ASM)

enable_testing()
add_subdirectory(../queue queue)
find_package(PkgConfig REQUIRED)
pkg_check_modules(TK REQUIRED IMPORTED_TARGET tk>=8.6)
find_path(NLOHMANN_JSON_INCLUDE_DIR NAMES nlohmann/json.hpp REQUIRED)
find_program(COOLDEX_CODEX NAMES codex PATHS "$ENV{HOME}/.cargo/bin" NO_DEFAULT_PATH REQUIRED)
set(COOLDEX_BROWSER "/mnt/c/Program Files/PowerShell/7/pwsh.exe" CACHE FILEPATH "Windows PowerShell 7 executable")

add_library(desk STATIC desk.cpp turn.cpp)
target_link_libraries(desk PUBLIC cooldex_queue)
target_include_directories(desk SYSTEM PUBLIC "${NLOHMANN_JSON_INCLUDE_DIR}")
target_compile_features(desk PUBLIC cxx_std_20)

# Embed the Tk view so the client can start outside the source directory.
set(screens style.tcl window.tcl transcript.tcl panels.tcl actions.tcl)
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS ${screens})
foreach(screen IN LISTS screens)
    file(READ "${screen}" view)
    string(APPEND ui "${view}\n")
endforeach()
configure_file(ui.h.in ui.h @ONLY)

add_executable(cooldex main.cpp transport.cpp)
target_include_directories(cooldex PRIVATE "${CMAKE_CURRENT_BINARY_DIR}")
target_compile_definitions(cooldex PRIVATE COOLDEX_CODEX="${COOLDEX_CODEX}" COOLDEX_BROWSER="${COOLDEX_BROWSER}")
target_link_libraries(cooldex PRIVATE desk PkgConfig::TK)

add_executable(desk_test desk_test.cpp)
target_link_libraries(desk_test PRIVATE desk)
add_test(NAME desk COMMAND desk_test)

foreach(target IN ITEMS desk cooldex desk_test)
    set_target_properties(${target} PROPERTIES CXX_EXTENSIONS OFF)
    target_compile_options(${target} PRIVATE -Wall -Wextra -Wpedantic -Werror)
endforeach()
