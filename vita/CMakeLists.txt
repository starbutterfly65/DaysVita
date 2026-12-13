# Template CMake for a PS Vita port. Copy to <project>/CMakeLists.txt (or merge the `if(VITA)` parts
# into the existing file so the desktop build keeps working). Edit the three VITA_* values.
cmake_minimum_required(VERSION 3.16)

# Must come before project(): finds the toolchain when run as plain `cmake -S . -B build`.
if(NOT DEFINED CMAKE_TOOLCHAIN_FILE)
  if(DEFINED ENV{VITASDK})
    set(CMAKE_TOOLCHAIN_FILE "$ENV{VITASDK}/share/vita.toolchain.cmake" CACHE PATH "toolchain file")
  else()
    message(FATAL_ERROR "Please define VITASDK to point to your SDK path!")
  endif()
endif()

project(daysengine_vita_probe C CXX)
include("${VITASDK}/share/vita.cmake" REQUIRED)   # after project(): defines vita_create_self/vpk

set(VITA_APP_NAME "DaysVita")
set(VITA_TITLEID  "DAYE00001")
set(VITA_VERSION  "01.00")        # must match NN.NN

# -std=gnu11: GCC 15 defaults to a newer C standard that rejects old C. -g keeps symbols for crash dumps.
set(CMAKE_C_FLAGS   "${CMAKE_C_FLAGS} -std=gnu11 -g -Wall -fsigned-char")
set(CMAKE_CXX_FLAGS "${CMAKE_CXX_FLAGS} -std=gnu++17 -g -Wall -fsigned-char")
set(CMAKE_C_FLAGS_RELEASE   "-O3 -ffast-math -DNDEBUG")
set(CMAKE_CXX_FLAGS_RELEASE "-O3 -ffast-math -DNDEBUG")

# Keep deterministic timeline and archive arithmetic reproducible across ARM
# and host builds; media decoding itself remains FFmpeg's responsibility.
set(CMAKE_C_FLAGS "${CMAKE_C_FLAGS} -ffp-contract=off")

# Float-Point Contract (for physics/replay accuracy)
# -ffp-contract=off: prevents fused multiply-add, keeps IEEE single-precision
# -ftrivial-auto-var-init=zero: zero-initializes automatic variables (GCC 13+)
# Only needed when game relies on specific float behavior or zeroed memory
# set(CMAKE_CXX_FLAGS "${CMAKE_CXX_FLAGS} -ffp-contract=off -ftrivial-auto-var-init=zero")

# Larger main memory budget (365 MiB instead of 256). Takes effect at install time. Released SDKs
# (2026.08) write ATTRIBUTE2=0 unless told otherwise, so this line is what turns it on. Small games
# (pong-sized) do not need it: delete the line to keep the default 256 MiB. Test with and without
# UNSAFE (below): whether the flag needs an unsafe eboot is unverified.
set(VITA_MKSFOEX_FLAGS "${VITA_MKSFOEX_FLAGS} -d ATTRIBUTE2=12")

add_executable(${PROJECT_NAME}
  src/main.c
  vita/vita_runtime.c          # heap/stack/clock settings, from the skill's assets/vita_runtime.c
)
target_compile_definitions(${PROJECT_NAME} PRIVATE __VITA_PORT__=1)
# Successful allocations must not synchronously open/write/close ux0: logs at
# every scene cut. Keep OOM reporting; enable detailed tracing only for diagnosis.
option(DAYSENGINE_TRACE_ALLOCATIONS "Log successful large allocations" OFF)
if(DAYSENGINE_TRACE_ALLOCATIONS)
  target_compile_definitions(${PROJECT_NAME} PRIVATE DAYSENGINE_TRACE_ALLOCATIONS=1)
endif()
target_link_options(${PROJECT_NAME} PRIVATE -Wl,--wrap=abort -Wl,--wrap=write -Wl,--wrap=malloc -Wl,--wrap=realloc)
# The local Vita linker script reserves this gap before the RW segment.
# vita-elf-create appends SCE module/import metadata to the RX segment;
# page alignment alone can leave less space than that metadata requires.
target_link_options(${PROJECT_NAME} PRIVATE -Wl,--defsym=__sce_headroom=0x10000)

set(DAYSENGINE_RUST_LIB "" CACHE FILEPATH "Path to libdaysengine.a built for armv7-sony-vita-newlibeabihf")
option(DAYSENGINE_LINK_FFMPEG "Link the VitaSDK FFmpeg static libraries" OFF)
set(DAYSENGINE_SDL3_LIB_DIR "" CACHE PATH "Directory containing the Vita SDL3 libSDL3.a")
set(DAYSENGINE_FFMPEG_LIB_DIR "" CACHE PATH "Directory containing the FFmpeg static libraries")
if(DAYSENGINE_RUST_LIB)
  if(NOT EXISTS "${DAYSENGINE_RUST_LIB}")
    message(FATAL_ERROR "DAYSENGINE_RUST_LIB does not exist: ${DAYSENGINE_RUST_LIB}")
  endif()
  target_compile_definitions(${PROJECT_NAME} PRIVATE DAYSENGINE_RUST_LINKED=1)
endif()

if(DAYSENGINE_LINK_FFMPEG)
  if(DAYSENGINE_FFMPEG_LIB_DIR)
    if(NOT EXISTS "${DAYSENGINE_FFMPEG_LIB_DIR}/libavcodec.a")
      message(FATAL_ERROR "DAYSENGINE_FFMPEG_LIB_DIR does not contain libavcodec.a: ${DAYSENGINE_FFMPEG_LIB_DIR}")
    endif()
    target_link_directories(${PROJECT_NAME} PRIVATE "${DAYSENGINE_FFMPEG_LIB_DIR}")
  endif()
  set(VITA_FFMPEG_LIBS
    avcodec avdevice avfilter avformat avutil swresample swscale
    z vorbis vorbisenc vorbisfile mp3lame mpg123 ogg m)
endif()

if(DAYSENGINE_SDL3_LIB_DIR)
  if(NOT EXISTS "${DAYSENGINE_SDL3_LIB_DIR}/libSDL3.a")
    message(FATAL_ERROR "DAYSENGINE_SDL3_LIB_DIR does not contain libSDL3.a: ${DAYSENGINE_SDL3_LIB_DIR}")
  endif()
  set(DAYSENGINE_SDL3_LIB "${DAYSENGINE_SDL3_LIB_DIR}/libSDL3.a")
endif()

# Pick ONE graphics route. Keep dependents before dependencies.
option(VITA_USE_VITAGL "Link vitaGL (OpenGL via GXM)" OFF)

set(VITA_STUBS
  SceAppMgr_stub
  SceDisplay_stub SceCtrl_stub SceTouch_stub SceMotion_stub
  SceAudio_stub SceGxm_stub ScePower_stub SceAppUtil_stub SceCommonDialog_stub
  SceAudioIn_stub SceHid_stub
)

if(VITA_USE_VITAGL)
  target_link_libraries(${PROJECT_NAME}
    vitaGL stdc++ m mathneon vitashark SceShaccCgExt taihen_stub SceShaccCg_stub
    SceKernelDmacMgr_stub SceAppMgr_stub)
endif()

target_link_libraries(${PROJECT_NAME}
  ${DAYSENGINE_RUST_LIB}
  ${DAYSENGINE_SDL3_LIB}
  ${VITA_FFMPEG_LIBS}
  ${VITA_STUBS}
  -pthread                                       # NOT bare -lpthread (needs --whole-archive via the driver)
)

target_compile_definitions(${PROJECT_NAME} PRIVATE DAYSENGINE_DATA_DIR="ux0:data/${VITA_APP_NAME}")

# Safe eboot by default. Add UNSAFE only for so-loaders / kubridge / ports that proved they need it,
# and tell users to enable "unsafe homebrew".
option(VITA_UNSAFE "Build an unsafe eboot" OFF)
if(VITA_UNSAFE)
  vita_create_self(${PROJECT_NAME}.self ${PROJECT_NAME} UNSAFE)
else()
  vita_create_self(${PROJECT_NAME}.self ${PROJECT_NAME})
endif()

set(LAUNCHER_BGM_FILES)
foreach(track bgm-dear-my-friend bgm-school-days bgm-akane-iro-no-sora bgm-ienai-kimochi)
  set(track_path "launcher/${track}.ogg")
  if(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/${track_path}")
    list(APPEND LAUNCHER_BGM_FILES FILE "${track_path}" "${track_path}")
  endif()
endforeach()

vita_create_vpk(${PROJECT_NAME}.vpk ${VITA_TITLEID} ${PROJECT_NAME}.self
  VERSION ${VITA_VERSION}
  NAME ${VITA_APP_NAME}
  FILE sce_sys/icon0.png sce_sys/icon0.png
  FILE sce_sys/livearea/contents/bg.png sce_sys/livearea/contents/bg.png
  FILE sce_sys/livearea/contents/startup.png sce_sys/livearea/contents/startup.png
  FILE sce_sys/livearea/contents/template.xml sce_sys/livearea/contents/template.xml
  FILE launcher/background.png launcher/background.png
  FILE launcher/logo.png launcher/logo.png
  FILE launcher/station.png launcher/station.png
  FILE launcher/hq_portrait.png launcher/hq_portrait.png
  FILE launcher/sd2005/cover.png launcher/sd2005/cover.png
  FILE launcher/sd2005/logo.png launcher/sd2005/logo.png
  FILE launcher/glyphs.png launcher/glyphs.png
  FILE launcher/button_hints.png launcher/button_hints.png
  FILE launcher/button_hints_sources.zip launcher/button_hints_sources.zip
  FILE ../assets/button-icons/NOTICE.md licenses/JK2VITA-icons-NOTICE.md
  FILE ../assets/button-icons/LICENSE-GPL-2.0.txt licenses/JK2VITA-icons-GPL-2.0.txt
  FILE launcher/bgm.ogg launcher/bgm.ogg
  ${LAUNCHER_BGM_FILES}
  FILE launcher/school_days_hq.png launcher/school_days_hq.png
  FILE launcher/shiny_days.png launcher/shiny_days.png
  FILE launcher/cross_days.png launcher/cross_days.png
  FILE launcher/shiny/background.png launcher/shiny/background.png
  FILE launcher/shiny/logo.png launcher/shiny/logo.png
  FILE launcher/shiny/title.png launcher/shiny/title.png
  FILE launcher/shiny/overlay.png launcher/shiny/overlay.png
  FILE launcher/shiny/story.png launcher/shiny/story.png
  FILE launcher/hq_story.png launcher/hq_story.png
  FILE launcher/cross/background.png launcher/cross/background.png
  FILE launcher/cross/overlay.png launcher/cross/overlay.png
  FILE launcher/cross/story.png launcher/cross/story.png
  FILE launcher/cross/logo.png launcher/cross/logo.png
  FILE ../assets/OFL-NotoSansTC.txt licenses/OFL-NotoSansTC.txt
  # Do NOT add commercial game data or libshacccg.suprx here. Users supply their own.
)

# Build:  cmake -S . -B build -DCMAKE_BUILD_TYPE=Release && cmake --build build
# Check:  python3 ~/.claude/skills/vita-port/scripts/check_vpk.py build/${PROJECT_NAME}.vpk
