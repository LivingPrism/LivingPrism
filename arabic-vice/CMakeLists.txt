cmake_minimum_required(VERSION 3.20)
project(ArabicVice VERSION 0.5.3 LANGUAGES CXX)

# ArabicVice - Native GTA VI (1.0.2.1 / Build 1794606036) Arabic Localization Engine
# Configure & Build (Release x64, static CRT /MT, zero external DLL dependencies):
#   cmake -S . -B build -G "Visual Studio 18 2026" -A x64
#   cmake --build build --config Release --parallel

if(NOT MSVC)
    message(FATAL_ERROR "ArabicVice builds with MSVC only (x64).")
endif()

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

# Static CRT (/MT in Release, /MTd in Debug) -> zero VCRUNTIME140.dll dependency!
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

set(AV_DEFINITIONS WIN32_LEAN_AND_MEAN NOMINMAX _CRT_SECURE_NO_WARNINGS UNICODE _UNICODE)

function(av_defaults target)
    set_property(TARGET ${target} PROPERTY MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")
    target_compile_definitions(${target} PRIVATE ${AV_DEFINITIONS})
    target_compile_options(${target} PRIVATE /W4 $<$<NOT:$<CONFIG:Debug>>:/O2> /EHsc /utf-8)
endfunction()

# ---- avcore : shared static library (shaper, pack_crypto, text_pack, config, gdi_font, scaleform_font, text_dumper, hooks)
add_library(avcore STATIC
    src/arabic_shaper.cpp
    src/config.cpp
    src/pack_crypto.cpp
    src/text_pack.cpp
    src/gdi_font.cpp
    src/scaleform_font.cpp
    src/text_dumper.cpp
    src/hooks.cpp
)
target_include_directories(avcore PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/src")
target_link_libraries(avcore PUBLIC kernel32 gdi32)
av_defaults(avcore)

# ---- ArabicVice.dll : pre-boot Larp native Arabic localization DLL ---------------------------
add_library(ArabicVice SHARED
    src/dllmain.cpp
)
set_target_properties(ArabicVice PROPERTIES PREFIX "" SUFFIX ".dll" OUTPUT_NAME "ArabicVice")
target_link_libraries(ArabicVice PRIVATE avcore kernel32 gdi32)
av_defaults(ArabicVice)

# ---- avpack_builder.exe : offline AVPK binary pack compiler ----------------------------------
add_executable(avpack_builder
    tools/avpack_builder.cpp
)
target_link_libraries(avpack_builder PRIVATE avcore kernel32 gdi32)
av_defaults(avpack_builder)

# ---- av_tests.exe : standalone offline verification test suite -------------------------------
add_executable(av_tests
    tests/av_tests.cpp
)
target_link_libraries(av_tests PRIVATE avcore kernel32 gdi32)
target_compile_definitions(av_tests PRIVATE AV_TEST_SOURCE_DIR=L"${CMAKE_CURRENT_SOURCE_DIR}")
av_defaults(av_tests)
