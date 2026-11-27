# The bundled ffmpeg decodes peer media (after a tap), so the copy in vendor/ffmpeg is
# bundled only when it hashes to the win-x64 pin in ffmpeg_pins.txt. A missing copy is a
# warning (thumbnails and voice notes stay off in that build); a different one stops the
# configure, since scripts/fetch_ffmpeg.ps1 replaces it with the pinned build.
# Sets HOLLOW_FFMPEG_EXE to the verified path, or leaves it empty.
set(HOLLOW_FFMPEG_EXE "")
file(STRINGS "${CMAKE_CURRENT_LIST_DIR}/ffmpeg_pins.txt" _hollow_ffmpeg_pins REGEX "^win-x64[ \t]")
list(LENGTH _hollow_ffmpeg_pins _hollow_ffmpeg_pin_count)
if(NOT _hollow_ffmpeg_pin_count EQUAL 1)
  message(FATAL_ERROR "third_party/ffmpeg/ffmpeg_pins.txt needs exactly one win-x64 line")
endif()
string(REGEX MATCH "^win-x64[ \t]+([0-9a-f]+)[ \t]" _hollow_ffmpeg_m "${_hollow_ffmpeg_pins}")
set(_hollow_ffmpeg_sha256 "${CMAKE_MATCH_1}")
string(LENGTH "${_hollow_ffmpeg_sha256}" _hollow_ffmpeg_len)
if(NOT _hollow_ffmpeg_len EQUAL 64)
  message(FATAL_ERROR "the win-x64 line in third_party/ffmpeg/ffmpeg_pins.txt has no sha256")
endif()

set(_hollow_ffmpeg_src "${CMAKE_CURRENT_LIST_DIR}/../../vendor/ffmpeg/ffmpeg-win-x64.exe")
get_filename_component(_hollow_ffmpeg_src "${_hollow_ffmpeg_src}" ABSOLUTE)
if(EXISTS "${_hollow_ffmpeg_src}")
  file(SHA256 "${_hollow_ffmpeg_src}" _hollow_ffmpeg_got)
  if(NOT "${_hollow_ffmpeg_got}" STREQUAL "${_hollow_ffmpeg_sha256}")
    message(FATAL_ERROR
      "vendor/ffmpeg/ffmpeg-win-x64.exe has sha256 ${_hollow_ffmpeg_got}, not the pinned "
      "${_hollow_ffmpeg_sha256}. Delete it and run scripts/fetch_ffmpeg.ps1.")
  endif()
  set(HOLLOW_FFMPEG_EXE "${_hollow_ffmpeg_src}")
  message(STATUS "ffmpeg pinned: sha256 ${_hollow_ffmpeg_sha256}")
else()
  message(WARNING
    "vendor/ffmpeg/ffmpeg-win-x64.exe not found. "
    "Run scripts/fetch_ffmpeg.ps1 to populate it. "
    "Video thumbnail extraction will be disabled at runtime.")
endif()
