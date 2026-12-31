cmake_minimum_required(VERSION 3.20)
project(cooldex_chat LANGUAGES CXX ASM)

enable_testing()
add_subdirectory(../queue queue)
find_path(NLOHMANN_JSON_INCLUDE_DIR NAMES nlohmann/json.hpp REQUIRED)
find_program(COOLDEX_CODEX NAMES codex PATHS "$ENV{HOME}/.cargo/bin" NO_DEFAULT_PATH REQUIRED)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
add_compile_options("$<$<COMPILE_LANGUAGE:CXX>:-Wall;-Wextra;-Wpedantic;-Werror>")

add_library(desk STATIC desk.cpp turn.cpp policy.S activity.cpp activity.S prompts.cpp projects.cpp)
target_link_libraries(desk PUBLIC cooldex_queue)
target_include_directories(desk PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
target_include_directories(desk SYSTEM PUBLIC "${NLOHMANN_JSON_INCLUDE_DIR}")
add_subdirectory(../phosphor phosphor)

add_executable(cooldex main.cpp transport.cpp)
target_compile_definitions(cooldex PRIVATE COOLDEX_CODEX="${COOLDEX_CODEX}")
target_link_libraries(cooldex PRIVATE phosphor)

add_executable(desk_test desk_test.cpp)
target_link_libraries(desk_test PRIVATE desk)
add_test(NAME desk COMMAND desk_test)

add_executable(projects_test projects_test.cpp)
target_link_libraries(projects_test PRIVATE desk)
add_test(NAME saved-projects COMMAND projects_test)

add_executable(delivery_test delivery_test.cpp)
target_link_libraries(delivery_test PRIVATE desk)
add_test(NAME window-delivery COMMAND delivery_test)
