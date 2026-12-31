find_package(SDL3 3.2 CONFIG REQUIRED)
find_package(SDL3_ttf 3.2 CONFIG REQUIRED)
find_package(ICU REQUIRED COMPONENTS uc)
find_file(PHOSPHOR_MONO DejaVuSansMono.ttf PATHS /usr/share/fonts/truetype/dejavu REQUIRED)
find_file(PHOSPHOR_BOLD DejaVuSansMono-Bold.ttf PATHS /usr/share/fonts/truetype/dejavu REQUIRED)
find_file(PHOSPHOR_SYMBOLS DejaVuSans.ttf PATHS /usr/share/fonts/truetype/dejavu REQUIRED)
find_file(PHOSPHOR_EMOJI unifont_upper.otf PATHS /usr/share/fonts/opentype/unifont REQUIRED)

add_library(raster STATIC raster.S)
add_library(typeset STATIC text.cpp lines.S caret.S)
target_link_libraries(typeset PUBLIC raster SDL3::SDL3 SDL3_ttf::SDL3_ttf ICU::uc)
foreach(font MONO BOLD SYMBOLS EMOJI)
    target_compile_definitions(typeset PRIVATE PHOSPHOR_${font}="${PHOSPHOR_${font}}")
endforeach()

add_library(phosphor STATIC
    studio.cpp viewport.S transcript.S
    input.cpp gestures.S pointer.S
    controls.cpp controls.S panels.cpp panels.S library.cpp
    paint.cpp chrome.S coaster.S)
target_include_directories(phosphor PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
target_link_libraries(phosphor PUBLIC typeset desk)

add_executable(raster_test raster_test.cpp)
target_link_libraries(raster_test PRIVATE raster)
add_test(NAME clipped-controls COMMAND raster_test)
add_executable(text_test text_test.cpp)
target_link_libraries(text_test PRIVATE typeset)
add_test(NAME incremental-text COMMAND text_test)
add_executable(coaster_test coaster_test.cpp)
target_link_libraries(coaster_test PRIVATE phosphor)
add_test(NAME train-damage COMMAND coaster_test)
add_executable(studio_test studio_test.cpp)
target_link_libraries(studio_test PRIVATE phosphor)
add_test(NAME window-interactions COMMAND studio_test)
add_executable(presentation_test presentation_test.cpp)
target_link_libraries(presentation_test PRIVATE phosphor)
add_test(NAME window-presentation COMMAND presentation_test)
